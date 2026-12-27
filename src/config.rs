//! Persistent configuration for wayrecording, stored at
//! `~/.config/wayrecording/config.toml`.
//!
//! WayPin's own configuration lives in `~/.config/waypin/`; nothing here ever
//! touches it.

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

pub const APP_NAME: &str = "wayrecording";
pub const DEFAULT_OUTPUT_DIR: &str = "~/Videos/WayRecording";
pub const DEFAULT_FILENAME_TEMPLATE: &str = "WayRecording_%Y-%m-%d_%H-%M-%S";
pub const DEFAULT_FORMAT: &str = "mp4";
pub const DEFAULT_FPS: u32 = 30;
pub const MAX_FPS: u32 = 120;
pub const MIN_FPS: u32 = 1;
pub const DEFAULT_HOTKEY: &str = "CTRL+SHIFT+2";
pub const MAX_DELAY_SECS: u32 = 60;
/// `off` | `system` | `mic` | `both`.
#[allow(dead_code)]
pub const AUDIO_MODES: [&str; 4] = ["off", "system", "mic", "both"];

/// Persistent user configuration (`~/.config/wayrecording/config.toml`).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(default)]
pub struct Config {
    /// Directory where recordings are saved (`~` is expanded).
    pub output_dir: String,
    /// strftime template (without extension); `{width}` / `{height}` are also
    /// expanded when known.
    pub filename_template: String,
    /// Recording container: `mp4` | `webm` | `gif`.
    pub format: String,
    /// Recording frame rate (1-120).
    pub fps: u32,
    /// Embed the mouse cursor in the video.
    pub cursor: bool,
    /// `off` (default) | `system` | `mic` | `both`.
    pub audio_mode: String,
    /// Sink name (or monitor source) for system audio; empty = default output.
    pub system_audio_device: String,
    /// Source name for microphone; empty = default input.
    pub mic_device: String,
    /// Application name (`application.name` / `media.name`) to capture for
    /// system audio; empty = all system audio. Ignored for `mic`.
    pub audio_app: String,
    /// Countdown between portal authorization and capture start (0-60 s).
    pub delay_secs: u32,
    /// Global shortcut toggling recording (start/stop).
    pub hotkey_record: String,
    /// Desktop notifications on countdown / start / finish / failure.
    pub notifications: bool,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            output_dir: DEFAULT_OUTPUT_DIR.into(),
            filename_template: DEFAULT_FILENAME_TEMPLATE.into(),
            format: DEFAULT_FORMAT.into(),
            fps: DEFAULT_FPS,
            cursor: true,
            audio_mode: "off".into(),
            system_audio_device: String::new(),
            mic_device: String::new(),
            audio_app: String::new(),
            delay_secs: 0,
            hotkey_record: DEFAULT_HOTKEY.into(),
            notifications: true,
        }
    }
}

impl Config {
    pub fn load() -> Self {
        Self::load_from(&config_path())
    }

    pub fn load_from(path: &Path) -> Self {
        match fs::read_to_string(path) {
            Ok(s) => match toml::from_str::<Config>(&s) {
                Ok(mut c) => {
                    c.sanitize();
                    c
                }
                Err(e) => {
                    log::warn!(
                        "invalid config at {}: {e:#}; using defaults",
                        path.display()
                    );
                    Config::default()
                }
            },
            Err(_) => {
                let c = Config::default();
                let _ = c.save_to(path);
                c
            }
        }
    }

    pub fn save(&self) -> Result<()> {
        self.save_to(&config_path())
    }

    pub fn save_to(&self, path: &Path) -> Result<()> {
        let s = toml::to_string_pretty(self)?;
        write_file_atomic(path, s.as_bytes())?;
        Ok(())
    }

    /// Repair invalid / out-of-range values so a malformed config (or a
    /// hand-edited value) can never break recording or the GUI.
    pub fn sanitize(&mut self) {
        self.output_dir = self.output_dir.trim().to_string();
        if self.output_dir.is_empty() {
            self.output_dir = DEFAULT_OUTPUT_DIR.into();
        }
        self.filename_template = self.filename_template.trim().to_string();
        if self.filename_template.is_empty() {
            self.filename_template = DEFAULT_FILENAME_TEMPLATE.into();
        }
        self.format = match self.format.trim().to_ascii_lowercase().as_str() {
            "webm" => "webm".into(),
            "gif" => "gif".into(),
            _ => "mp4".into(),
        };
        self.fps = self.fps.clamp(MIN_FPS, MAX_FPS);
        self.audio_mode = match self.audio_mode.trim().to_ascii_lowercase().as_str() {
            "system" => "system".into(),
            "mic" => "mic".into(),
            "both" => "both".into(),
            _ => "off".into(),
        };
        self.system_audio_device = self.system_audio_device.trim().to_string();
        self.mic_device = self.mic_device.trim().to_string();
        self.audio_app = self.audio_app.trim().to_string();
        self.delay_secs = self.delay_secs.min(MAX_DELAY_SECS);
        self.hotkey_record =
            normalize_hotkey(&self.hotkey_record).unwrap_or_else(|| DEFAULT_HOTKEY.into());
    }

    pub fn output_dir_path(&self) -> PathBuf {
        expand_tilde(&self.output_dir)
    }

    /// Pick a fresh output path for a screen recording using the configured
    /// directory, filename template and format.
    pub fn next_record_path(&self) -> PathBuf {
        unique_output_path(
            &self.output_dir_path(),
            &self.filename_template,
            record_ext(&self.format),
        )
    }
}

/// Extension for a recording format string (lenient).
pub fn record_ext(format: &str) -> &'static str {
    match format.trim().to_ascii_lowercase().as_str() {
        "webm" => "webm",
        "gif" => "gif",
        _ => "mp4",
    }
}

/// Build a non-existing output path from `dir`, a strftime template and an
/// extension. When the name already exists, `_1`, `_2`, … is appended.
pub fn unique_output_path(dir: &Path, template: &str, ext: &str) -> PathBuf {
    let now = chrono::Local::now();
    let stem = now.format(template).to_string();
    unique_output_path_at(dir, &stem, ext)
}

/// Deterministic helper behind [`unique_output_path`] (testable).
pub fn unique_output_path_at(dir: &Path, stem: &str, ext: &str) -> PathBuf {
    let mut candidate = dir.join(format!("{stem}.{ext}"));
    let mut n = 1;
    while candidate.exists() {
        candidate = dir.join(format!("{stem}_{n}.{ext}"));
        n += 1;
    }
    candidate
}

pub fn expand_tilde(p: &str) -> PathBuf {
    if p == "~" {
        return dirs::home_dir().unwrap_or_else(|| PathBuf::from("/"));
    }
    if let Some(rest) = p.strip_prefix("~/") {
        if let Some(home) = dirs::home_dir() {
            return home.join(rest);
        }
    }
    PathBuf::from(p)
}

pub fn config_dir() -> PathBuf {
    dirs::config_dir()
        .unwrap_or_else(|| PathBuf::from("~/.config"))
        .join(APP_NAME)
}

pub fn config_path() -> PathBuf {
    config_dir().join("config.toml")
}

pub fn data_dir() -> PathBuf {
    dirs::data_dir()
        .unwrap_or_else(|| PathBuf::from("~/.local/share"))
        .join(APP_NAME)
}

pub fn runtime_dir() -> PathBuf {
    if let Ok(d) = std::env::var("XDG_RUNTIME_DIR") {
        PathBuf::from(d).join(APP_NAME)
    } else {
        PathBuf::from(format!("/tmp/{APP_NAME}-{}", unsafe { libc::getuid() }))
    }
}

pub fn ipc_socket_path() -> PathBuf {
    runtime_dir().join("ipc.sock")
}

/// PID file used by standalone `wayrecording record` runs.
pub fn record_pid_path() -> PathBuf {
    runtime_dir().join(format!("record-{}.pid", unsafe { libc::geteuid() }))
}

pub fn daemon_log_path() -> PathBuf {
    runtime_dir().join("daemon.log")
}

pub fn autostart_path() -> PathBuf {
    dirs::config_dir()
        .unwrap_or_else(|| PathBuf::from("~/.config"))
        .join("autostart")
        .join(format!("{APP_NAME}.desktop"))
}

/// Absolute path of the currently running executable, symlinks resolved.
pub fn current_exe() -> PathBuf {
    std::env::current_exe()
        .ok()
        .and_then(|p| fs::canonicalize(&p).ok())
        .unwrap_or_else(|| PathBuf::from(APP_NAME))
}

/// Content of the XDG autostart entry pointing at `<exe> daemon`.
pub fn autostart_entry(exe: &Path) -> String {
    format!(
        "[Desktop Entry]\nType=Application\nName=WayRecording\nName[zh_CN]=WayRecording 录屏\nComment=Wayland screen recorder\nExec=\"{}\" daemon\nIcon=media-record\nTerminal=false\nNoDisplay=true\nX-GNOME-Autostart-enabled=true\n",
        exe.display()
    )
}

/// Write (or remove) the XDG autostart entry. Returns the new state.
pub fn set_autostart(enable: bool) -> Result<bool> {
    set_autostart_at(&autostart_path(), &current_exe(), enable)
}

pub fn set_autostart_at(path: &Path, exe: &Path, enable: bool) -> Result<bool> {
    if enable {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).with_context(|| format!("创建目录 {}", parent.display()))?;
        }
        write_file_atomic(path, autostart_entry(exe).as_bytes())?;
    } else if path.exists() {
        fs::remove_file(path).with_context(|| format!("删除 {}", path.display()))?;
    }
    Ok(enable)
}

pub fn autostart_enabled() -> bool {
    autostart_path().exists()
}

/// Normalize a shortcut string into the canonical `MOD+MOD+Key` form used by
/// the GlobalShortcuts portal (e.g. `ctrl + alt + 7` -> `CTRL+ALT+7`).
/// Returns `None` for malformed strings, duplicate keys or a bare printable
/// key without a modifier (which would hijack normal typing globally).
/// Rule (identical to WayPin): at least one Ctrl/Alt/Shift/Logo, or F1–F12.
pub fn normalize_hotkey(s: &str) -> Option<String> {
    let mut ctrl = false;
    let mut alt = false;
    let mut shift = false;
    let mut logo = false;
    let mut key: Option<String> = None;
    for part in s.split('+') {
        let p = part.trim();
        if p.is_empty() {
            continue;
        }
        match p.to_ascii_lowercase().as_str() {
            "ctrl" | "control" => ctrl = true,
            "alt" => alt = true,
            "shift" => shift = true,
            "super" | "meta" | "logo" | "win" => logo = true,
            _ => {
                if key.is_some() {
                    return None;
                }
                key = normalize_hotkey_key(p);
                key.as_ref()?;
            }
        }
    }
    let key = key?;
    let is_function =
        key.starts_with('F') && key.len() >= 2 && key[1..].chars().all(|c| c.is_ascii_digit());
    if !(ctrl || alt || shift || logo || is_function) {
        return None;
    }
    let mut parts = Vec::with_capacity(5);
    if ctrl {
        parts.push("CTRL");
    }
    if alt {
        parts.push("ALT");
    }
    if shift {
        parts.push("SHIFT");
    }
    if logo {
        parts.push("LOGO");
    }
    parts.push(&key);
    Some(parts.join("+"))
}

fn normalize_hotkey_key(token: &str) -> Option<String> {
    let t = token.trim();
    if t.is_empty() {
        return None;
    }
    if t.chars().count() == 1 {
        return Some(t.to_ascii_uppercase());
    }
    let lower = t.to_ascii_lowercase();
    if lower.starts_with('f') && lower.len() >= 2 && lower[1..].chars().all(|c| c.is_ascii_digit())
    {
        return Some(lower.to_ascii_uppercase());
    }
    let mapped = match lower.as_str() {
        "space" => "space",
        "tab" => "Tab",
        "enter" | "return" => "Return",
        "backspace" => "BackSpace",
        "delete" | "del" => "Delete",
        "esc" | "escape" => "Escape",
        "home" => "Home",
        "end" => "End",
        "pageup" | "page_up" => "Page_Up",
        "pagedown" | "page_down" => "Page_Down",
        "insert" | "ins" => "Insert",
        "minus" => "minus",
        "equal" => "equal",
        "comma" => "comma",
        "period" => "period",
        "slash" => "slash",
        "backslash" => "backslash",
        "semicolon" => "semicolon",
        "apostrophe" => "apostrophe",
        "grave" => "grave",
        "bracketleft" => "bracketleft",
        "bracketright" => "bracketright",
        "print" => "Print",
        _ => return None,
    };
    Some(mapped.into())
}

/// Atomically write `bytes` to `path` (temp file in the same directory +
/// fsync + rename). On failure the temp file is removed.
pub fn write_file_atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent).with_context(|| format!("创建目录 {}", parent.display()))?;
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or(APP_NAME);
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let tmp = parent.join(format!(".{name}.tmp-{}-{nonce}", std::process::id()));
    let result = (|| -> Result<()> {
        let mut f =
            fs::File::create(&tmp).with_context(|| format!("创建 {}", tmp.display()))?;
        f.write_all(bytes)
            .with_context(|| format!("写入 {}", tmp.display()))?;
        f.sync_all()
            .with_context(|| format!("同步 {}", tmp.display()))?;
        fs::rename(&tmp, path).with_context(|| format!("替换 {}", path.display()))?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "wayrecording-cfg-test-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn defaults_match_spec() {
        let c = Config::default();
        assert_eq!(c.output_dir, "~/Videos/WayRecording");
        assert_eq!(c.filename_template, "WayRecording_%Y-%m-%d_%H-%M-%S");
        assert_eq!(c.format, "mp4");
        assert_eq!(c.fps, 30);
        assert!(c.cursor);
        assert_eq!(c.audio_mode, "off");
        assert_eq!(c.system_audio_device, "");
        assert_eq!(c.mic_device, "");
        assert_eq!(c.audio_app, "");
        assert_eq!(c.delay_secs, 0);
        assert_eq!(c.hotkey_record, "CTRL+SHIFT+2");
        assert!(c.notifications);
    }

    #[test]
    fn sanitize_repairs_invalid_values() {
        let mut c = Config {
            output_dir: "   ".into(),
            filename_template: "\t".into(),
            format: "AVI".into(),
            fps: 999,
            cursor: false,
            audio_mode: "loud".into(),
            system_audio_device: "  sink-1  ".into(),
            mic_device: " mic-1 ".into(),
            audio_app: "  Firefox ".into(),
            delay_secs: 500,
            hotkey_record: "bogus".into(),
            notifications: false,
        };
        c.sanitize();
        assert_eq!(c.output_dir, DEFAULT_OUTPUT_DIR);
        assert_eq!(c.filename_template, DEFAULT_FILENAME_TEMPLATE);
        assert_eq!(c.format, "mp4");
        assert_eq!(c.fps, 120);
        assert!(!c.cursor);
        assert_eq!(c.audio_mode, "off");
        assert_eq!(c.system_audio_device, "sink-1");
        assert_eq!(c.mic_device, "mic-1");
        assert_eq!(c.audio_app, "Firefox");
        assert_eq!(c.delay_secs, 60);
        assert_eq!(c.hotkey_record, "CTRL+SHIFT+2");
        assert!(!c.notifications);

        let mut low = Config {
            fps: 0,
            format: "webm".into(),
            audio_mode: "BOTH".into(),
            delay_secs: 0,
            hotkey_record: "ctrl + f8".into(),
            ..Config::default()
        };
        low.sanitize();
        assert_eq!(low.fps, 1);
        assert_eq!(low.format, "webm");
        assert_eq!(low.audio_mode, "both");
        assert_eq!(low.hotkey_record, "CTRL+F8");
    }

    #[test]
    fn sanitize_accepts_all_audio_modes() {
        for m in AUDIO_MODES {
            let mut c = Config {
                audio_mode: m.to_string(),
                ..Config::default()
            };
            c.sanitize();
            assert_eq!(c.audio_mode, m);
        }
        let mut c = Config {
            audio_mode: "MIC".into(),
            ..Config::default()
        };
        c.sanitize();
        assert_eq!(c.audio_mode, "mic");
    }

    #[test]
    fn hotkey_normalization() {
        assert_eq!(
            normalize_hotkey("ctrl + alt + 7").as_deref(),
            Some("CTRL+ALT+7")
        );
        assert_eq!(
            normalize_hotkey("Shift+Ctrl+f1").as_deref(),
            Some("CTRL+SHIFT+F1")
        );
        assert_eq!(normalize_hotkey("F9").as_deref(), Some("F9"));
        assert_eq!(
            normalize_hotkey("super+print").as_deref(),
            Some("LOGO+Print")
        );
        assert_eq!(normalize_hotkey("ctrl+alt"), None);
        assert_eq!(normalize_hotkey("ctrl+a+b"), None);
        assert_eq!(normalize_hotkey("a"), None);
        assert_eq!(normalize_hotkey("ctrl+"), None);
        assert_eq!(normalize_hotkey("hyper+k"), None);
        assert_eq!(
            normalize_hotkey("ctrl + shift + 2").as_deref(),
            Some("CTRL+SHIFT+2")
        );
        assert_eq!(
            normalize_hotkey("ctrl+f12").as_deref(),
            Some("CTRL+F12")
        );
        assert_eq!(normalize_hotkey("alt+space").as_deref(), Some("ALT+space"));
    }

    #[test]
    fn config_roundtrip_persists_all_fields() {
        let dir = tmp_dir("roundtrip");
        let path = dir.join("config.toml");
        let mut c = Config::default();
        c.output_dir = "~/Videos/Custom".into();
        c.filename_template = "Rec_%Y%m%d".into();
        c.format = "webm".into();
        c.fps = 60;
        c.cursor = false;
        c.audio_mode = "both".into();
        c.system_audio_device = "alsa_output.foo".into();
        c.mic_device = "alsa_input.bar".into();
        c.audio_app = "Firefox".into();
        c.delay_secs = 5;
        c.hotkey_record = "ctrl+alt+r".into();
        c.notifications = false;
        c.sanitize();
        c.save_to(&path).unwrap();
        let loaded = Config::load_from(&path);
        assert_eq!(loaded, c);
        assert_eq!(loaded.hotkey_record, "CTRL+ALT+R");
        // No temp files left behind.
        let leftovers: Vec<_> = fs::read_dir(&dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().starts_with('.'))
            .collect();
        assert!(leftovers.is_empty());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn missing_file_creates_default_and_invalid_file_falls_back() {
        let dir = tmp_dir("invalid");
        let path = dir.join("config.toml");
        let c = Config::load_from(&path);
        assert_eq!(c, Config::default());
        assert!(path.exists(), "default config should be written");

        fs::write(&path, "this is = not toml [").unwrap();
        let c2 = Config::load_from(&path);
        assert_eq!(c2, Config::default());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn legacy_partial_config_keeps_defaults() {
        let dir = tmp_dir("partial");
        let path = dir.join("config.toml");
        fs::write(&path, "format = \"gif\"\nfps = 12\n").unwrap();
        let c = Config::load_from(&path);
        assert_eq!(c.format, "gif");
        assert_eq!(c.fps, 12);
        assert_eq!(c.audio_mode, "off");
        assert_eq!(c.hotkey_record, "CTRL+SHIFT+2");
        assert_eq!(c.output_dir, "~/Videos/WayRecording");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn unique_output_paths_avoid_collisions() {
        let dir = tmp_dir("paths");
        let first = unique_output_path_at(&dir, "Rec", "mp4");
        assert_eq!(first, dir.join("Rec.mp4"));
        fs::write(&first, b"x").unwrap();
        let second = unique_output_path_at(&dir, "Rec", "mp4");
        assert_eq!(second, dir.join("Rec_1.mp4"));
        fs::write(&second, b"x").unwrap();
        assert_eq!(unique_output_path_at(&dir, "Rec", "webm"), dir.join("Rec.webm"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn template_expansion_uses_strftime() {
        let out = unique_output_path(Path::new("/tmp/wayrecording-does-not-exist"), "%Y", "mp4");
        let year = chrono::Local::now().format("%Y").to_string();
        assert_eq!(out, PathBuf::from(format!("/tmp/wayrecording-does-not-exist/{year}.mp4")));
    }

    #[test]
    fn record_ext_maps_formats() {
        assert_eq!(record_ext("mp4"), "mp4");
        assert_eq!(record_ext("WEBM"), "webm");
        assert_eq!(record_ext("gif"), "gif");
        assert_eq!(record_ext("bogus"), "mp4");
    }

    #[test]
    fn autostart_entry_has_exec_daemon() {
        let entry = autostart_entry(Path::new("/opt/bin/wayrecording"));
        assert!(entry.contains("Exec=\"/opt/bin/wayrecording\" daemon"));
        assert!(entry.contains("Type=Application"));
    }

    #[test]
    fn autostart_toggle_writes_and_removes() {
        let dir = tmp_dir("autostart");
        let path = dir.join("autostart").join("wayrecording.desktop");
        let exe = Path::new("/usr/local/bin/wayrecording");
        assert!(set_autostart_at(&path, exe, true).unwrap());
        assert!(path.exists());
        let text = fs::read_to_string(&path).unwrap();
        assert!(text.contains("Exec=\"/usr/local/bin/wayrecording\" daemon"));
        assert!(!set_autostart_at(&path, exe, false).unwrap());
        assert!(!path.exists());
        // Disabling twice is fine (idempotent; reports false = now disabled).
        assert!(!set_autostart_at(&path, exe, false).unwrap());
        let _ = fs::remove_dir_all(&dir);
    }
}
