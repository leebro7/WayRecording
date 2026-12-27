//! Single-instance IPC over a Unix socket in
//! `$XDG_RUNTIME_DIR/wayrecording/ipc.sock`.
//!
//! The daemon listens; CLI invocations send one-line commands: `record`,
//! `record-stop`, `settings`, `quit`, `ping`. The daemon's handler returns the
//! reply text synchronously (`ERR ...` is reported as an error to the client).

use crate::config;
use anyhow::{Context, Result, anyhow};
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

pub fn socket_path() -> PathBuf {
    config::ipc_socket_path()
}

/// Send a command to the running daemon and return its reply line.
pub fn send(command: &str) -> Result<String> {
    let path = socket_path();
    let mut stream = UnixStream::connect(&path)
        .with_context(|| format!("没有正在运行的 wayrecording daemon（{}）", path.display()))?;
    // Generous read timeout: `quit` waits for an active recording to finish
    // writing before the daemon replies.
    stream.set_read_timeout(Some(Duration::from_secs(25)))?;
    stream.set_write_timeout(Some(Duration::from_secs(5)))?;
    writeln!(stream, "{command}").context("发送 IPC 命令失败")?;
    stream.flush()?;
    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    reader.read_line(&mut line).context("读取 IPC 回复失败")?;
    let line = line.trim().to_string();
    if let Some(rest) = line.strip_prefix("ERR ") {
        return Err(anyhow!("{rest}"));
    }
    Ok(line.strip_prefix("OK ").unwrap_or(&line).to_string())
}

/// Is a daemon currently listening?
pub fn is_running() -> bool {
    UnixStream::connect(socket_path()).is_ok()
}

/// Start the IPC listener thread. `handler` is called on a per-connection
/// thread with each command line; its return value is sent back to the client
/// (`ERR ` prefix -> error reply, otherwise `OK <reply>`).
pub fn spawn_server<F>(handler: F) -> Result<()>
where
    F: Fn(&str) -> String + Send + Sync + 'static,
{
    let path = socket_path();
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("创建 IPC 目录 {}", parent.display()))?;
    }
    if path.exists() {
        // Stale socket from a previous crash, or another daemon.
        if UnixStream::connect(&path).is_err() {
            let _ = std::fs::remove_file(&path);
        } else {
            return Err(anyhow!("已有 wayrecording daemon 正在运行"));
        }
    }
    let listener = UnixListener::bind(&path)
        .with_context(|| format!("绑定 IPC socket {}", path.display()))?;
    let handler = Arc::new(handler);
    std::thread::Builder::new()
        .name("wayrecording-ipc".into())
        .spawn(move || {
            for conn in listener.incoming() {
                let Ok(stream) = conn else { continue };
                let cb = handler.clone();
                std::thread::spawn(move || handle_client(stream, cb));
            }
        })
        .context("启动 IPC 线程失败")?;
    Ok(())
}

fn handle_client<F>(stream: UnixStream, handler: Arc<F>)
where
    F: Fn(&str) -> String + Send + Sync + 'static,
{
    let Ok(mut writer) = stream.try_clone() else {
        return;
    };
    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    if reader.read_line(&mut line).is_err() {
        return;
    }
    let cmd = line.trim().to_string();
    if cmd.is_empty() {
        return;
    }
    if cmd == "ping" {
        let _ = writeln!(writer, "OK pong");
        return;
    }
    let reply = handler(&cmd);
    let _ = if reply.starts_with("ERR ") || reply.starts_with("OK ") {
        writeln!(writer, "{reply}")
    } else {
        writeln!(writer, "OK {reply}")
    };
    let _ = writer.flush();
}

/// Remove the socket file (called on clean shutdown).
pub fn cleanup() {
    let _ = std::fs::remove_file(socket_path());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn socket_path_is_inside_runtime_dir() {
        let p = socket_path();
        assert!(p.ends_with("wayrecording/ipc.sock"));
    }
}
