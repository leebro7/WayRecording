//! Global shortcut via `org.freedesktop.portal.GlobalShortcuts` (v2).
//!
//! KWin's portal backend (KGlobalAccel) owns the real key grab. We create a
//! portal session, bind the single `record` shortcut (description
//! 「录制屏幕（开始/停止）」, preferred trigger from `hotkey_record`), then
//! listen for `Activated` signals. Nothing here talks to KGlobalAccel
//! directly. KDE may show a confirmation dialog for the shortcut the first
//! time it is bound.

use anyhow::{Context, Result, anyhow};
use std::collections::HashMap;
use std::sync::Arc;
use zbus::blocking::{Connection, Proxy};
use zbus::zvariant::{ObjectPath, OwnedObjectPath, OwnedValue, Value};

pub const PORTAL_DEST: &str = "org.freedesktop.portal.Desktop";
pub const PORTAL_PATH: &str = "/org/freedesktop/portal/desktop";
pub const IFACE: &str = "org.freedesktop.portal.GlobalShortcuts";
/// Shortcut id bound through the portal.
pub const RECORD_ID: &str = "record";
pub const RECORD_DESC: &str = "录制屏幕（开始/停止）";

pub(crate) fn sender_fragment(conn: &Connection) -> String {
    conn.unique_name()
        .map(|n| n.to_string().trim_start_matches(':').replace('.', "_"))
        .unwrap_or_default()
}

pub(crate) fn request_path(conn: &Connection, token: &str) -> String {
    format!(
        "/org/freedesktop/portal/desktop/request/{}/{}",
        sender_fragment(conn),
        token
    )
}

pub(crate) fn new_token(prefix: &str) -> String {
    let n = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    format!("wayrecording_{prefix}_{}_{}", std::process::id(), n)
}

/// Invoke a portal Request-based method, waiting for its `Response` signal.
/// Returns the results map, or an error when the response code is non-zero.
pub(crate) fn call_request<B>(
    conn: &Connection,
    proxy: &Proxy<'_>,
    method: &str,
    body: &B,
    token: &str,
) -> Result<HashMap<String, OwnedValue>>
where
    B: serde::Serialize + zbus::zvariant::DynamicType,
{
    let path = request_path(conn, token);
    let req = Proxy::new(
        conn,
        PORTAL_DEST,
        path.as_str(),
        "org.freedesktop.portal.Request",
    )?;
    let signals = req
        .receive_signal("Response")
        .with_context(|| format!("订阅 {method} 的 Response 失败"))?;

    let reply = proxy
        .call_method(method, body)
        .with_context(|| format!("调用 portal {method} 失败"))?;
    let handle: OwnedObjectPath = reply
        .body()
        .deserialize()
        .with_context(|| format!("解析 {method} 返回值失败"))?;

    let signals: Box<dyn Iterator<Item = zbus::Message>> = if handle.to_string() == path {
        Box::new(signals)
    } else {
        let handle_str = handle.to_string();
        let p2 = Proxy::new(
            conn,
            PORTAL_DEST,
            handle_str.as_str(),
            "org.freedesktop.portal.Request",
        )?;
        Box::new(p2.receive_signal("Response")?)
    };
    for msg in signals {
        if msg.header().path().map(|p| p.to_string()) != Some(handle.to_string()) {
            continue;
        }
        let (code, results): (u32, HashMap<String, OwnedValue>) = msg
            .body()
            .deserialize()
            .with_context(|| format!("解析 {method} 的 Response 失败"))?;
        if code != 0 {
            return Err(anyhow!("portal {method} 失败（response code {code}）"));
        }
        return Ok(results);
    }
    Err(anyhow!("portal {method} 的 Response 流已结束"))
}

/// Bind the `record` shortcut and call `on_activate()` for every activation.
/// Blocks forever; run it on a dedicated thread.
pub fn run(trigger: String, on_activate: Arc<dyn Fn() + Send + Sync>) -> Result<()> {
    let conn = Connection::session().context("连接会话 D-Bus 失败")?;
    let proxy = Proxy::new(&conn, PORTAL_DEST, PORTAL_PATH, IFACE)
        .context("创建 GlobalShortcuts portal 代理失败")?;

    let version: u32 = proxy.get_property("version").unwrap_or(1);
    log::info!("GlobalShortcuts portal version {version}");

    // 1. CreateSession
    let token = new_token("create");
    let session_token = new_token("session");
    let mut opts: HashMap<String, Value<'static>> = HashMap::new();
    opts.insert("handle_token".into(), Value::from(token.clone()));
    opts.insert(
        "session_handle_token".into(),
        Value::from(session_token.clone()),
    );
    let results = call_request(&conn, &proxy, "CreateSession", &(opts,), &token)
        .context("创建 GlobalShortcuts 会话失败")?;
    let session_handle = results
        .get("session_handle")
        .and_then(|v| String::try_from(v.try_clone().ok()?).ok())
        .unwrap_or_else(|| {
            format!(
                "/org/freedesktop/portal/desktop/session/{}/{}",
                sender_fragment(&conn),
                session_token
            )
        });
    log::info!("GlobalShortcuts session: {session_handle}");
    let session_path = ObjectPath::try_from(session_handle.clone())
        .context("portal 返回了无效的会话路径")?
        .into_owned();

    // 2. BindShortcuts: exactly one shortcut, `record`.
    let mut props: HashMap<String, Value<'static>> = HashMap::new();
    props.insert("description".into(), Value::from(RECORD_DESC.to_string()));
    props.insert("preferred_trigger".into(), Value::from(trigger.clone()));
    let shortcuts: Vec<(String, HashMap<String, Value<'static>>)> =
        vec![(RECORD_ID.to_string(), props)];
    let bind_token = new_token("bind");
    let mut bind_opts: HashMap<String, Value<'static>> = HashMap::new();
    bind_opts.insert("handle_token".into(), Value::from(bind_token.clone()));
    let results = call_request(
        &conn,
        &proxy,
        "BindShortcuts",
        &(session_path.clone(), shortcuts, String::new(), bind_opts),
        &bind_token,
    );
    match &results {
        Ok(res) => {
            if let Some(v) = res.get("shortcuts") {
                log::info!("bound shortcuts: {v:?}");
            } else {
                log::info!("BindShortcuts completed");
            }
        }
        Err(e) => {
            log::warn!("BindShortcuts failed: {e:#}");
            return Err(anyhow!("BindShortcuts 失败: {e:#}"));
        }
    }

    // 3. Listen for Activated.
    let signals = proxy
        .receive_signal("Activated")
        .context("订阅 Activated 信号失败")?;
    log::info!("listening for global shortcut activations (trigger {trigger})");
    for msg in signals {
        let body = match msg
            .body()
            .deserialize::<(OwnedObjectPath, String, u64, HashMap<String, OwnedValue>)>()
        {
            Ok(b) => b,
            Err(e) => {
                log::warn!("bad Activated signal: {e}");
                continue;
            }
        };
        let (_session, shortcut_id, _ts, _opts) = body;
        if shortcut_id == RECORD_ID {
            log::info!("shortcut {shortcut_id} activated");
            on_activate();
        } else {
            log::debug!("unknown shortcut id {shortcut_id}");
        }
    }
    Ok(())
}

/// Spawn the portal shortcut thread; failures are logged, not fatal (tray
/// menu, IPC and CLI still work).
pub fn spawn(trigger: String, on_activate: Arc<dyn Fn() + Send + Sync>) {
    std::thread::Builder::new()
        .name("wayrecording-hotkeys".into())
        .spawn(move || {
            if let Err(e) = run(trigger, on_activate) {
                log::warn!("global shortcut unavailable: {e:#}");
            }
        })
        .ok();
}
