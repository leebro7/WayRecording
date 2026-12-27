//! Desktop notifications via `org.freedesktop.Notifications`.
//!
//! Notifications are strictly best-effort: failures are logged, never
//! propagated. The returned id can be passed back as `replaces_id` to update
//! the same bubble (used for the delay countdown and its "started" follow-up).

use std::collections::HashMap;
use zbus::blocking::{Connection, Proxy};
use zbus::zvariant::Value;

pub const APP_NAME: &str = "WayRecording";
pub const ICON: &str = "media-record-symbolic";

/// Show a notification with a 4 s timeout. Returns the notification id (0 on
/// failure). Kept as the simple non-replacing entry point for callers that
/// don't need to update the bubble.
#[allow(dead_code)]
pub fn notify(summary: &str, body: &str) -> u32 {
    notify_with(0, summary, body, 4000)
}

/// Show / replace a notification. Returns the id assigned by the server (0 on
/// failure).
pub fn notify_with(replaces_id: u32, summary: &str, body: &str, timeout_ms: i32) -> u32 {
    match try_notify(replaces_id, summary, body, timeout_ms) {
        Ok(id) => id,
        Err(e) => {
            log::warn!("notification failed: {e:#}");
            0
        }
    }
}

fn try_notify(replaces_id: u32, summary: &str, body: &str, timeout_ms: i32) -> anyhow::Result<u32> {
    let conn = Connection::session()?;
    let proxy = Proxy::new(
        &conn,
        "org.freedesktop.Notifications",
        "/org/freedesktop/Notifications",
        "org.freedesktop.Notifications",
    )?;
    let hints: HashMap<&str, Value<'_>> = HashMap::new();
    let actions: Vec<&str> = Vec::new();
    let reply = proxy.call_method(
        "Notify",
        &(
            APP_NAME,
            replaces_id,
            ICON,
            summary,
            body,
            actions,
            hints,
            timeout_ms,
        ),
    )?;
    let id: u32 = reply.body().deserialize().unwrap_or(0);
    Ok(id)
}
