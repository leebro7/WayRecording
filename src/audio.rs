//! Audio capture for wayrecording.
//!
//! Design (see README "音频与分应用实现" for the full rationale):
//!
//! * All audio is recorded by `parecord` (pulseaudio-utils, talking to
//!   PipeWire's pulse compatibility layer) into 16-bit 48 kHz stereo WAV files
//!   in a private temp directory, concurrently with the video capture.
//! * System audio  -> `parecord --device=<sink>.monitor` (or an explicit source).
//! * Microphone    -> `parecord --device=<input source>`.
//! * Per-app audio -> `parecord --monitor-stream=<sink-input index>`, where the
//!   index comes from `pactl list sink-inputs` and the application is matched by
//!   `application.name` / `media.name` / `application.process.binary`.
//!   After spawning we verify through `pw-dump` that the capture stream is
//!   actually linked to that application's node: `parecord` silently falls back
//!   to the default source when the target vanished, so a mere exit code is
//!   not proof of success.
//! * When the video capture ends, the helper processes are stopped with
//!   SIGINT (so the WAV headers are finalized) and the audio tracks are muxed
//!   onto the video-only temp file with ffmpeg (AAC for MP4, Opus/Vorbis for
//!   WebM, `-shortest`, `+faststart`).

use crate::config::Config;
use crate::record::RecordFormat;
use anyhow::{Context, Result, bail};
use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::time::{Duration, Instant};

pub const AUDIO_SAMPLE_RATE: u32 = 48_000;
pub const AUDIO_CHANNELS: u32 = 2;
/// Minimum size of a usable WAV: 44-byte header + ~0.1 s of 48 kHz stereo s16.
const MIN_WAV_BYTES: u64 = 44 + 4000;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum AudioMode {
    #[default]
    Off,
    System,
    Mic,
    Both,
}

impl AudioMode {
    /// Lenient parse (unknown -> `Off`), mirroring `Config::sanitize`.
    pub fn parse(s: &str) -> Self {
        Self::parse_strict(s).unwrap_or(AudioMode::Off)
    }

    pub fn parse_strict(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "off" => Some(AudioMode::Off),
            "system" => Some(AudioMode::System),
            "mic" => Some(AudioMode::Mic),
            "both" => Some(AudioMode::Both),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            AudioMode::Off => "off",
            AudioMode::System => "system",
            AudioMode::Mic => "mic",
            AudioMode::Both => "both",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            AudioMode::Off => "不录音",
            AudioMode::System => "系统声音（内置）",
            AudioMode::Mic => "麦克风（外置）",
            AudioMode::Both => "系统声音 + 麦克风",
        }
    }

    pub fn wants_system(self) -> bool {
        matches!(self, AudioMode::System | AudioMode::Both)
    }

    pub fn wants_mic(self) -> bool {
        matches!(self, AudioMode::Mic | AudioMode::Both)
    }
}

/// Audio part of a recording request (config or CLI).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AudioOptions {
    pub mode: AudioMode,
    /// Empty = default output (monitor of the default sink).
    pub system_device: String,
    /// Empty = default input source.
    pub mic_device: String,
    /// Empty = all system audio; otherwise only the named application.
    pub app: String,
}

impl AudioOptions {
    pub fn from_config(cfg: &Config) -> Self {
        Self {
            mode: AudioMode::parse(&cfg.audio_mode),
            system_device: cfg.system_audio_device.clone(),
            mic_device: cfg.mic_device.clone(),
            app: cfg.audio_app.clone(),
        }
    }

    pub fn active(&self) -> bool {
        self.mode != AudioMode::Off
    }

    /// Human-readable one-liner for logs / doctor.
    pub fn summary(&self) -> String {
        if !self.active() {
            return "off（不录音）".into();
        }
        let mut parts = vec![self.mode.label().to_string()];
        if self.mode.wants_system() {
            if !self.app.is_empty() {
                parts.push(format!("仅应用「{}」", self.app));
            }
            if !self.system_device.is_empty() {
                parts.push(format!("输出设备 {}", self.system_device));
            }
        }
        if self.mode.wants_mic() && !self.mic_device.is_empty() {
            parts.push(format!("麦克风 {}", self.mic_device));
        }
        parts.join("，")
    }
}

/// An output sink or input source reported by `pactl`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AudioDevice {
    pub name: String,
    pub description: String,
    pub is_monitor: bool,
}

impl AudioDevice {
    /// `Description — name` (or just the name when they are equal / empty).
    pub fn display(&self) -> String {
        let desc = self.description.trim();
        if desc.is_empty() || desc == self.name {
            self.name.clone()
        } else {
            format!("{desc} — {}", self.name)
        }
    }
}

/// One PulseAudio/PipeWire sink-input (an application currently producing
/// audio).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AppStream {
    pub index: u32,
    pub app_name: String,
    pub media_name: String,
    pub binary: String,
    pub corked: bool,
}

impl AppStream {
    pub fn display_name(&self) -> String {
        if !self.app_name.is_empty() {
            self.app_name.clone()
        } else if !self.media_name.is_empty() {
            self.media_name.clone()
        } else if !self.binary.is_empty() {
            self.binary.clone()
        } else {
            format!("应用 #{}", self.index)
        }
    }

    pub fn display_label(&self) -> String {
        let name = self.display_name();
        if !self.media_name.is_empty() && self.media_name != name {
            format!("{name} — {}", self.media_name)
        } else {
            name
        }
    }
}

/// Snapshot of the audio graph, gathered from `pactl`.
#[derive(Clone, Debug, Default)]
pub struct AudioSnapshot {
    pub pactl_ok: bool,
    pub sinks: Vec<AudioDevice>,
    pub sources: Vec<AudioDevice>,
    pub default_sink: String,
    pub default_source: String,
    pub sink_inputs: Vec<AppStream>,
}

impl AudioSnapshot {
    /// Non-monitor sources (real inputs such as microphones).
    pub fn mic_sources(&self) -> Vec<&AudioDevice> {
        self.sources.iter().filter(|s| !s.is_monitor).collect()
    }

    /// Sink-inputs that are currently playing (not corked), deduplicated by
    /// application name (used in tests / diagnostics; the GUI uses
    /// `app_choices`).
    #[allow(dead_code)]
    pub fn playing_apps(&self) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        for si in &self.sink_inputs {
            if si.corked {
                continue;
            }
            let name = si.display_name();
            if !name.is_empty() && !out.contains(&name) {
                out.push(name);
            }
        }
        out
    }
}

// ---------------------------------------------------------------------------
// pactl parsing (pure, unit-tested)
// ---------------------------------------------------------------------------

fn quoted_value(line: &str) -> Option<String> {
    let (_, v) = line.split_once('=')?;
    let v = v.trim();
    let v = v
        .strip_prefix('"')
        .and_then(|s| s.strip_suffix('"'))
        .unwrap_or(v);
    Some(v.to_string())
}

fn is_monitor_source(name: &str, monitor_of_sink: &str) -> bool {
    let m = monitor_of_sink.trim();
    !(m.is_empty() || m == "n/a") || name.ends_with(".monitor")
}

/// Parse `pactl list sinks` or `pactl list sources`.
pub fn parse_pactl_devices(text: &str, source: bool) -> Vec<AudioDevice> {
    let header = if source { "Source #" } else { "Sink #" };
    let mut out = Vec::new();
    let mut cur: Option<(String, String, String)> = None; // name, description, monitor_of_sink
    let flush = |cur: &mut Option<(String, String, String)>, out: &mut Vec<AudioDevice>| {
        if let Some((name, description, monitor_of)) = cur.take() {
            if name.is_empty() {
                return;
            }
            out.push(AudioDevice {
                is_monitor: if source {
                    is_monitor_source(&name, &monitor_of)
                } else {
                    false
                },
                name,
                description,
            });
        }
    };
    for raw in text.lines() {
        let line = raw.trim();
        // A new block starts with the exact header ("Sink #12", "Source #3").
        // "Sink Input #" / "Source Output #" must not match.
        if let Some(rest) = line.strip_prefix(header) {
            if rest.chars().next().is_some_and(|c| c.is_ascii_digit()) {
                flush(&mut cur, &mut out);
                cur = Some((String::new(), String::new(), String::new()));
                continue;
            }
        }
        let Some(entry) = cur.as_mut() else {
            continue;
        };
        // Only look at the block's top-level property lines (indented once),
        // never at nested "Properties:" entries.
        if let Some(v) = line.strip_prefix("Name:") {
            if entry.0.is_empty() {
                entry.0 = v.trim().to_string();
            }
        } else if let Some(v) = line.strip_prefix("Description:") {
            if entry.1.is_empty() {
                entry.1 = v.trim().to_string();
            }
        } else if let Some(v) = line.strip_prefix("Monitor of Sink:") {
            entry.2 = v.trim().to_string();
        }
    }
    flush(&mut cur, &mut out);
    out
}

/// Parse `pactl list short sinks` / `pactl list short sources` (fallback when
/// the verbose listing is unavailable). Fields are tab-separated:
/// `index<TAB>name<TAB>driver<TAB>spec<TAB>state`.
pub fn parse_short_devices(text: &str, source: bool) -> Vec<AudioDevice> {
    let mut out = Vec::new();
    for line in text.lines() {
        let cols: Vec<&str> = line.split('\t').collect();
        if cols.len() < 2 {
            continue;
        }
        let name = cols[1].trim();
        if name.is_empty() {
            continue;
        }
        out.push(AudioDevice {
            name: name.to_string(),
            description: String::new(),
            is_monitor: source && name.ends_with(".monitor"),
        });
    }
    out
}

/// Parse `pactl list sink-inputs`.
pub fn parse_sink_inputs(text: &str) -> Vec<AppStream> {
    let mut out = Vec::new();
    let mut cur: Option<AppStream> = None;
    let flush = |cur: &mut Option<AppStream>, out: &mut Vec<AppStream>| {
        if let Some(si) = cur.take() {
            out.push(si);
        }
    };
    for raw in text.lines() {
        let line = raw.trim();
        if let Some(rest) = line.strip_prefix("Sink Input #") {
            if let Ok(index) = rest.trim().parse::<u32>() {
                flush(&mut cur, &mut out);
                cur = Some(AppStream {
                    index,
                    app_name: String::new(),
                    media_name: String::new(),
                    binary: String::new(),
                    corked: false,
                });
                continue;
            }
        }
        let Some(si) = cur.as_mut() else {
            continue;
        };
        if let Some(v) = line.strip_prefix("Corked:") {
            si.corked = v.trim().eq_ignore_ascii_case("yes");
        } else if line.starts_with("application.name") && line.contains('=') {
            if si.app_name.is_empty() {
                si.app_name = quoted_value(line).unwrap_or_default();
            }
        } else if line.starts_with("media.name") && line.contains('=') {
            if si.media_name.is_empty() {
                si.media_name = quoted_value(line).unwrap_or_default();
            }
        } else if line.starts_with("application.process.binary") && line.contains('=') {
            if si.binary.is_empty() {
                si.binary = quoted_value(line).unwrap_or_default();
            }
        }
    }
    flush(&mut cur, &mut out);
    out
}

fn pactl(args: &[&str]) -> Option<String> {
    let out = Command::new("pactl").args(args).output().ok()?;
    if !out.status.success() {
        return None;
    }
    Some(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// Gather the current audio graph from `pactl` (best effort, never fails:
/// missing tools simply yield an empty snapshot with `pactl_ok == false`).
pub fn gather_snapshot() -> AudioSnapshot {
    let mut snap = AudioSnapshot::default();
    let Some(sinks_text) = pactl(&["list", "sinks"]) else {
        // Distinguish "pactl missing / server down" from an empty graph.
        snap.pactl_ok = false;
        return snap;
    };
    snap.pactl_ok = true;
    snap.sinks = parse_pactl_devices(&sinks_text, false);
    if snap.sinks.is_empty() {
        if let Some(short) = pactl(&["list", "short", "sinks"]) {
            snap.sinks = parse_short_devices(&short, false);
        }
    }
    if let Some(src) = pactl(&["list", "sources"]) {
        snap.sources = parse_pactl_devices(&src, true);
    }
    if snap.sources.is_empty() {
        if let Some(short) = pactl(&["list", "short", "sources"]) {
            snap.sources = parse_short_devices(&short, true);
        }
    }
    snap.default_sink = pactl(&["get-default-sink"])
        .map(|s| s.trim().to_string())
        .unwrap_or_default();
    snap.default_source = pactl(&["get-default-source"])
        .map(|s| s.trim().to_string())
        .unwrap_or_default();
    snap.sink_inputs = pactl(&["list", "sink-inputs"])
        .map(|t| parse_sink_inputs(&t))
        .unwrap_or_default();
    snap
}

// ---------------------------------------------------------------------------
// Resolution: request + snapshot -> concrete capture plan (pure, tested)
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TrackSource {
    /// Record from a named PulseAudio source (`parecord --device`).
    Source(String),
    /// Record from the monitor of one sink-input (`parecord --monitor-stream`).
    MonitorStream(u32),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AudioTrack {
    pub source: TrackSource,
    /// Short label shown in logs / notifications ("系统声音", "麦克风", ...).
    pub label: String,
    /// Human readable detail for CLI output / diagnostics.
    pub detail: String,
}

fn names(list: &[AudioDevice]) -> String {
    let v: Vec<&str> = list.iter().map(|d| d.name.as_str()).collect();
    if v.is_empty() {
        "（无）".into()
    } else {
        v.join(", ")
    }
}

/// Resolve the PulseAudio/PipeWire source that carries system audio.
pub fn resolve_system_source(device: &str, snap: &AudioSnapshot) -> Result<String> {
    let device = device.trim();
    // A monitor source derived from a sink we know exists is trusted even if
    // the source listing was momentarily incomplete: PipeWire always exposes
    // `<sink>.monitor` for every sink. Explicitly named sources are checked
    // against the enumerated sources so a typo fails loudly (parecord itself
    // would silently fall back to the default source).
    let mut from_known_sink = false;
    let name = if device.is_empty() {
        if snap.default_sink.is_empty() {
            bail!(
                "未找到默认输出设备（pactl get-default-sink 为空）。请确认 PipeWire/PulseAudio 正在运行，或在设置里指定系统声音设备。"
            );
        }
        let cand = format!("{}.monitor", snap.default_sink);
        if !snap.sinks.is_empty() && !snap.sinks.iter().any(|s| s.name == snap.default_sink) {
            bail!(
                "系统声音来源「{cand}」不存在。可用输出: {}；可用来源: {}",
                names(&snap.sinks),
                names(&snap.sources)
            );
        }
        from_known_sink = true;
        cand
    } else if device.ends_with(".monitor") {
        device.to_string()
    } else if snap.sinks.iter().any(|s| s.name == device) {
        // A sink name: record its monitor source.
        from_known_sink = true;
        format!("{device}.monitor")
    } else if snap.sources.iter().any(|s| s.name == device) {
        // An explicit source name (monitor or anything else).
        device.to_string()
    } else {
        // Try `<device>.monitor` (covers sinks when the sink list was truncated)
        // and otherwise report a clear error.
        let cand = format!("{device}.monitor");
        if snap.sources.is_empty() {
            cand
        } else {
            bail!(
                "系统声音设备「{device}」不存在（尝试过 {cand}）。可用输出: {}；可用来源: {}",
                names(&snap.sinks),
                names(&snap.sources)
            )
        }
    };
    if !from_known_sink && !snap.sources.is_empty() && !snap.sources.iter().any(|s| s.name == name) {
        bail!(
            "系统声音来源「{name}」不存在。可用输出: {}；可用来源: {}",
            names(&snap.sinks),
            names(&snap.sources)
        );
    }
    Ok(name)
}

/// Resolve the microphone (real input) source. A monitor source is never
/// accepted as a microphone: on machines without an input device the default
/// source is often the output's monitor, and silently recording system audio
/// as "mic" would be wrong.
pub fn resolve_mic_source(device: &str, snap: &AudioSnapshot) -> Result<String> {
    let device = device.trim();
    if !device.is_empty() {
        let Some(src) = snap.sources.iter().find(|s| s.name == device) else {
            bail!(
                "麦克风设备「{device}」不存在。可用麦克风输入: {}",
                names(&snap.mic_sources().into_iter().cloned().collect::<Vec<_>>())
            );
        };
        if src.is_monitor || device.ends_with(".monitor") {
            bail!("麦克风设备「{device}」是系统声音回环（monitor），不是麦克风输入，请选择真实输入设备");
        }
        return Ok(device.to_string());
    }
    let def = snap.default_source.trim();
    if def.is_empty() {
        bail!(
            "未找到可用的麦克风/输入设备（没有默认输入）。请连接麦克风，或在设置里选择麦克风设备。"
        );
    }
    if def.ends_with(".monitor")
        || snap
            .sources
            .iter()
            .any(|s| s.name == def && s.is_monitor)
    {
        bail!(
            "未找到可用的麦克风/输入设备：系统默认输入「{def}」是系统声音回环（monitor）。请连接麦克风，或在设置里指定麦克风设备。"
        );
    }
    Ok(def.to_string())
}

/// Does `needle` select this sink-input? Case-insensitive: exact or substring
/// match against `application.name`, `media.name` or `application.process.binary`.
pub fn app_matches(stream: &AppStream, needle: &str) -> bool {
    let needle = needle.trim().to_lowercase();
    if needle.is_empty() {
        return true;
    }
    let hit = |v: &str| {
        let v = v.trim().to_lowercase();
        !v.is_empty() && (v == needle || v.contains(&needle))
    };
    hit(&stream.app_name) || hit(&stream.media_name) || hit(&stream.binary)
}

/// Turn an audio request + graph snapshot into concrete tracks to record.
pub fn plan_tracks(opts: &AudioOptions, snap: &AudioSnapshot) -> Result<Vec<AudioTrack>> {
    if !opts.active() {
        return Ok(Vec::new());
    }
    if !snap.pactl_ok {
        bail!(
            "无法查询音频设备：pactl 不可用（请确认已安装 pulseaudio-utils 且 PipeWire/PulseAudio 正在运行）"
        );
    }
    let mut tracks = Vec::new();
    if opts.mode.wants_system() {
        let app = opts.app.trim();
        if app.is_empty() {
            let src = resolve_system_source(&opts.system_device, snap)?;
            tracks.push(AudioTrack {
                label: "系统声音".into(),
                detail: format!("来源 {src}"),
                source: TrackSource::Source(src),
            });
        } else {
            let matches: Vec<&AppStream> =
                snap.sink_inputs.iter().filter(|s| app_matches(s, app)).collect();
            if matches.is_empty() {
                bail!(
                    "分应用音频：没有找到正在播放音频的应用「{app}」。请先让该应用播放声音（pactl list sink-inputs 可查看当前播放流），或在设置里刷新应用列表 / 留空以录制全部系统声音。"
                );
            }
            let active: Vec<&&AppStream> = matches.iter().filter(|s| !s.corked).collect();
            if active.is_empty() {
                bail!(
                    "分应用音频：应用「{app}」当前已暂停（sink-input 处于 corked 状态，没有在播放声音），请先播放音频再录制。"
                );
            }
            for si in active {
                tracks.push(AudioTrack {
                    label: format!("分应用音频（{}）", si.display_label()),
                    detail: format!("monitor-stream #{}", si.index),
                    source: TrackSource::MonitorStream(si.index),
                });
            }
        }
    }
    if opts.mode.wants_mic() {
        let src = resolve_mic_source(&opts.mic_device, snap)?;
        tracks.push(AudioTrack {
            label: "麦克风".into(),
            detail: format!("输入 {src}"),
            source: TrackSource::Source(src),
        });
    }
    Ok(tracks)
}

/// Pre-flight used before opening the portal dialog so missing devices or an
/// app that is not playing fail immediately with a clear message.
pub fn preflight(opts: &AudioOptions) -> Result<Vec<AudioTrack>> {
    if !opts.active() {
        return Ok(Vec::new());
    }
    let snap = gather_snapshot();
    plan_tracks(opts, &snap)
}

// ---------------------------------------------------------------------------
// pw-dump link verification (pure JSON helper + runtime wrapper)
// ---------------------------------------------------------------------------

fn prop_u64(props: &serde_json::Value, key: &str) -> Option<u64> {
    props.get(key).and_then(|v| {
        v.as_u64()
            .or_else(|| v.as_str().and_then(|s| s.parse::<u64>().ok()))
    })
}

/// Check a `pw-dump` document: is our `parecord` capture stream (a
/// `Stream/Input/Audio` node whose unique `media.name` is `stream_name`)
/// linked from the sink-input node whose `object.serial` equals
/// `sink_input_index`?
pub fn verify_monitor_link(dump: &serde_json::Value, stream_name: &str, sink_input_index: u32) -> bool {
    let Some(arr) = dump.as_array() else {
        return false;
    };
    let mut capture: Option<u64> = None;
    let mut app_node: Option<u64> = None;
    for o in arr {
        if o.get("type").and_then(|v| v.as_str()) != Some("PipeWire:Interface:Node") {
            continue;
        }
        let Some(id) = o.get("id").and_then(|v| v.as_u64()) else {
            continue;
        };
        let Some(props) = o.pointer("/info/props") else {
            continue;
        };
        let class = props.get("media.class").and_then(|v| v.as_str()).unwrap_or("");
        let media_name = props.get("media.name").and_then(|v| v.as_str()).unwrap_or("");
        // `parecord` creates a capture node whose `application.name` is the
        // `--client-name` we pass ("wayrecording"); identify our helper by the
        // unique per-track `media.name` (`--stream-name wayrecording-audio-N`).
        if class == "Stream/Input/Audio" && media_name == stream_name {
            capture = Some(id);
        } else if class == "Stream/Output/Audio"
            && prop_u64(props, "object.serial") == Some(sink_input_index as u64)
        {
            app_node = Some(id);
        }
    }
    let (Some(cap), Some(app)) = (capture, app_node) else {
        return false;
    };
    // The capture stream must be linked directly from the application node
    // (not from the sink monitor the fallback would connect to).
    arr.iter().any(|o| {
        if o.get("type").and_then(|v| v.as_str()) != Some("PipeWire:Interface:Link") {
            return false;
        }
        let info = o.get("info");
        let out = info.and_then(|i| i.get("output-node-id")).and_then(|v| v.as_u64());
        let inp = info.and_then(|i| i.get("input-node-id")).and_then(|v| v.as_u64());
        out == Some(app) && inp == Some(cap)
    })
}

/// `Ok(true)` = linked, `Ok(false)` = not linked yet; `Err` = cannot verify
/// (pw-dump missing/broken) so the caller skips verification with a warning.
fn pw_dump_links(stream_name: &str, sink_input_index: u32) -> Result<bool, String> {
    let out = match Command::new("pw-dump").stderr(Stdio::null()).output() {
        Ok(o) => o,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Err("未安装 pw-dump".into())
        }
        Err(e) => return Err(format!("运行 pw-dump 失败: {e}")),
    };
    if !out.status.success() {
        return Err("pw-dump 返回非零状态".into());
    }
    let v: serde_json::Value =
        serde_json::from_slice(&out.stdout).map_err(|e| format!("解析 pw-dump JSON 失败: {e}"))?;
    Ok(verify_monitor_link(&v, stream_name, sink_input_index))
}

// ---------------------------------------------------------------------------
// parecord helpers
// ---------------------------------------------------------------------------

fn read_tail(path: &Path) -> String {
    let mut s = String::new();
    if let Ok(mut f) = File::open(path) {
        let _ = f.read_to_string(&mut s);
    }
    let t = s.trim();
    if t.len() > 300 {
        t[t.len() - 300..].to_string()
    } else {
        t.to_string()
    }
}

fn describe_status(status: Option<ExitStatus>) -> String {
    use std::os::unix::process::ExitStatusExt;
    match status {
        Some(s) => match s.code() {
            Some(c) => format!("退出码 {c}"),
            None => match s.signal() {
                Some(sig) => format!("被信号 {sig} 终止"),
                None => "未知状态".into(),
            },
        },
        None => "未退出".into(),
    }
}

struct TrackRec {
    child: Child,
    wav: PathBuf,
    err_path: PathBuf,
    label: String,
    stream_name: String,
    sink_input_index: Option<u32>,
    exit: Option<ExitStatus>,
}

impl TrackRec {
    fn reap(&mut self) {
        if self.exit.is_none() {
            if let Ok(Some(st)) = self.child.try_wait() {
                self.exit = Some(st);
            }
        }
    }

    fn signal(&self, sig: i32) {
        let pid = self.child.id() as i32;
        if pid > 1 {
            unsafe {
                libc::kill(pid, sig);
            }
        }
    }
}

/// A finished, usable audio track on disk.
#[derive(Clone, Debug)]
pub struct AudioFile {
    pub label: String,
    pub path: PathBuf,
    /// Actual duration of the recorded WAV in seconds (from its RIFF header).
    /// The mux step trims (or left-pads with silence) the difference against
    /// the video duration so the two tracks always end together.
    pub duration_secs: f64,
}

/// Bytes per second of the 48 kHz stereo s16le WAV files `parecord` writes.
const WAV_BYTES_PER_SEC: f64 =
    (AUDIO_SAMPLE_RATE as f64) * (AUDIO_CHANNELS as f64) * 2.0;

/// Duration in seconds of a PCM WAV file written by `parecord`.
///
/// Parses the RIFF `data` chunk size when available, falling back to the file
/// size minus a standard 44-byte header (also used while the header still
/// carries a placeholder size, e.g. if a helper was killed hard).
pub fn wav_duration_secs(path: &Path) -> Result<f64> {
    use std::io::Read;
    let mut f = File::open(path).with_context(|| format!("打开 {}", path.display()))?;
    let len = f.metadata().map(|m| m.len()).unwrap_or(0);
    let mut head = [0u8; 128];
    let n = f.read(&mut head).unwrap_or(0);
    let h = &head[..n];
    let mut data_bytes: Option<u64> = None;
    if n >= 12 && &h[0..4] == b"RIFF" && &h[8..12] == b"WAVE" {
        let mut off = 12usize;
        while off + 8 <= n {
            let id = &h[off..off + 4];
            let sz = u32::from_le_bytes([h[off + 4], h[off + 5], h[off + 6], h[off + 7]])
                as u64;
            if id == b"data" {
                let avail = len.saturating_sub(off as u64 + 8);
                data_bytes = Some(if sz == 0 || sz == 0xFFFF_FFFF {
                    avail
                } else {
                    sz.min(avail)
                });
                break;
            }
            off += 8 + sz as usize + (sz as usize & 1);
        }
    }
    let bytes = data_bytes.unwrap_or_else(|| len.saturating_sub(44));
    Ok(bytes as f64 / WAV_BYTES_PER_SEC)
}

/// Running `parecord` helper processes for one recording.
pub struct AudioRecorder {
    tracks: Vec<TrackRec>,
}

impl AudioRecorder {
    pub fn is_empty(&self) -> bool {
        self.tracks.is_empty()
    }

    pub fn track_count(&self) -> usize {
        self.tracks.len()
    }

    /// Resolve the plan against the *current* audio graph and start one
    /// `parecord` helper per track. Fails with a clear message if nothing can
    /// be recorded (tool missing, device gone, app not playing).
    pub fn start(opts: &AudioOptions, tmp_dir: &Path) -> Result<Self> {
        if !opts.active() {
            return Ok(Self { tracks: Vec::new() });
        }
        let snap = gather_snapshot();
        let plan = plan_tracks(opts, &snap)?;
        Self::start_tracks(&plan, tmp_dir)
    }

    pub fn start_tracks(plan: &[AudioTrack], tmp_dir: &Path) -> Result<Self> {
        fs::create_dir_all(tmp_dir).with_context(|| format!("创建临时目录 {}", tmp_dir.display()))?;
        let mut rec = Self { tracks: Vec::new() };
        for (i, track) in plan.iter().enumerate() {
            let stream_name = format!("wayrecording-audio-{i}");
            let wav = tmp_dir.join(format!("audio-{i}.wav"));
            let err_path = tmp_dir.join(format!("audio-{i}.err"));
            let _ = fs::remove_file(&wav);
            let mut cmd = Command::new("parecord");
            cmd.arg("--client-name=wayrecording")
                .arg("--stream-name")
                .arg(&stream_name)
                .arg(format!("--rate={AUDIO_SAMPLE_RATE}"))
                .arg(format!("--channels={AUDIO_CHANNELS}"))
                .arg("--format=s16le")
                .arg("--file-format=wav");
            match &track.source {
                TrackSource::Source(src) => {
                    cmd.arg("--device").arg(src);
                }
                TrackSource::MonitorStream(idx) => {
                    cmd.arg("--monitor-stream").arg(idx.to_string());
                }
            }
            cmd.arg(&wav)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::from(
                    File::create(&err_path)
                        .with_context(|| format!("创建 {}", err_path.display()))?,
                ));
            let child = match cmd.spawn() {
                Ok(c) => c,
                Err(e) => {
                    drop(rec);
                    bail!(
                        "启动音频录制工具 parecord 失败（请安装 pulseaudio-utils）: {e}"
                    );
                }
            };
            log::info!("audio: started {} -> {}", track.label, track.detail);
            rec.tracks.push(TrackRec {
                child,
                wav,
                err_path,
                label: track.label.clone(),
                stream_name,
                sink_input_index: match track.source {
                    TrackSource::MonitorStream(idx) => Some(idx),
                    TrackSource::Source(_) => None,
                },
                exit: None,
            });
        }
        // Verify per-app helpers really got linked to the application node.
        for idx in 0..rec.tracks.len() {
            let Some(si) = rec.tracks[idx].sink_input_index else {
                continue;
            };
            let stream = rec.tracks[idx].stream_name.clone();
            let label = rec.tracks[idx].label.clone();
            let mut verified = false;
            for attempt in 0..10 {
                rec.tracks[idx].reap();
                if rec.tracks[idx].exit.is_some() {
                    break;
                }
                match pw_dump_links(&stream, si) {
                    Ok(true) => {
                        verified = true;
                        break;
                    }
                    Ok(false) => {}
                    Err(e) => {
                        // pw-dump missing or broken: cannot verify, accept.
                        log::warn!("audio: 无法通过 pw-dump 校验分应用连接（{e}），跳过校验");
                        verified = true;
                        break;
                    }
                }
                if attempt < 9 {
                    std::thread::sleep(Duration::from_millis(120));
                }
            }
            if !verified {
                let tail = read_tail(&rec.tracks[idx].err_path);
                let status = describe_status(rec.tracks[idx].exit);
                bail!(
                    "分应用音频捕获失败：{label} 未连接到目标应用（应用可能刚刚停止播放；{status}{}）",
                    if tail.is_empty() {
                        String::new()
                    } else {
                        format!("；{tail}")
                    }
                );
            }
        }
        std::thread::sleep(Duration::from_millis(60));
        rec.check_health()?;
        Ok(rec)
    }

    /// Called periodically during capture: any helper that exited on its own
    /// means the audio track is broken, and the recording must not silently
    /// continue without it.
    pub fn check_health(&mut self) -> Result<()> {
        for tr in &mut self.tracks {
            tr.reap();
            if let Some(st) = tr.exit {
                let tail = read_tail(&tr.err_path);
                bail!(
                    "音频录制进程提前退出（{}）：{}{}",
                    tr.label,
                    describe_status(Some(st)),
                    if tail.is_empty() {
                        String::new()
                    } else {
                        format!("（{tail}）")
                    }
                );
            }
        }
        Ok(())
    }

    /// Stop all helpers gracefully (SIGINT so parecord finalizes the WAV
    /// header), escalate if they hang, and return the usable tracks.
    pub fn finish(mut self) -> Result<Vec<AudioFile>> {
        if self.tracks.is_empty() {
            return Ok(Vec::new());
        }
        for tr in &self.tracks {
            if tr.exit.is_none() {
                tr.signal(libc::SIGINT);
            }
        }
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            for tr in &mut self.tracks {
                tr.reap();
            }
            if self.tracks.iter().all(|t| t.exit.is_some()) || Instant::now() >= deadline {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        for sig in [libc::SIGTERM, libc::SIGKILL] {
            if self.tracks.iter().all(|t| t.exit.is_some()) {
                break;
            }
            for tr in &self.tracks {
                if tr.exit.is_none() {
                    tr.signal(sig);
                }
            }
            let d = Instant::now() + Duration::from_millis(400);
            while Instant::now() < d {
                for tr in &mut self.tracks {
                    tr.reap();
                }
                if self.tracks.iter().all(|t| t.exit.is_some()) {
                    break;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
        }
        let tracks = std::mem::take(&mut self.tracks);
        let mut files = Vec::new();
        let mut errors = Vec::new();
        for mut tr in tracks {
            if tr.exit.is_none() {
                tr.exit = tr.child.wait().ok();
            }
            let st = tr.exit;
            let tail = read_tail(&tr.err_path);
            let len = fs::metadata(&tr.wav).map(|m| m.len()).unwrap_or(0);
            // SIGINT/SIGTERM come from our own stop request; an explicit
            // non-zero exit code is a real failure.
            let stopped_ok = match st {
                Some(s) => s.success() || s.code().is_none(),
                None => false,
            };
            if stopped_ok && len >= MIN_WAV_BYTES {
                let duration_secs = wav_duration_secs(&tr.wav).unwrap_or_else(|_| {
                    len.saturating_sub(44) as f64 / WAV_BYTES_PER_SEC
                });
                files.push(AudioFile {
                    label: tr.label.clone(),
                    path: tr.wav.clone(),
                    duration_secs,
                });
            } else {
                errors.push(format!(
                    "{}: {}，WAV {} 字节{}",
                    tr.label,
                    describe_status(st),
                    len,
                    if tail.is_empty() {
                        String::new()
                    } else {
                        format!("（{tail}）")
                    }
                ));
            }
            let _ = fs::remove_file(&tr.err_path);
        }
        if !errors.is_empty() {
            bail!("音频录制收尾失败: {}", errors.join("; "));
        }
        Ok(files)
    }
}

impl Drop for AudioRecorder {
    fn drop(&mut self) {
        if self.tracks.is_empty() {
            return;
        }
        for tr in &self.tracks {
            if tr.exit.is_none() {
                tr.signal(libc::SIGTERM);
            }
        }
        let deadline = Instant::now() + Duration::from_millis(300);
        loop {
            for tr in &mut self.tracks {
                tr.reap();
            }
            if self.tracks.iter().all(|t| t.exit.is_some()) || Instant::now() >= deadline {
                break;
            }
            std::thread::sleep(Duration::from_millis(15));
        }
        for tr in &mut self.tracks {
            if tr.exit.is_none() {
                tr.signal(libc::SIGKILL);
                tr.exit = tr.child.wait().ok();
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Muxing audio + video with ffmpeg
// ---------------------------------------------------------------------------

/// Build the ffmpeg argument list that muxes the video-only temp file with
/// one or more WAV tracks.
pub fn mux_args(
    video: &Path,
    video_duration: f64,
    files: &[AudioFile],
    format: RecordFormat,
    output: &Path,
    has_opus: bool,
    has_vorbis: bool,
) -> Result<Vec<String>> {
    if files.is_empty() {
        bail!("没有音频轨道可合并");
    }
    if format == RecordFormat::Gif {
        bail!("GIF 不支持音频");
    }
    if !(video_duration.is_finite() && video_duration > 0.0) {
        bail!("视频时长无效（{video_duration}），无法对齐音频");
    }
    let v = video_duration;
    let mut a: Vec<String> = vec![
        "-hide_banner".into(),
        "-loglevel".into(),
        "error".into(),
        "-y".into(),
        "-i".into(),
        video.to_string_lossy().into_owned(),
    ];
    for f in files {
        a.push("-i".into());
        a.push(f.path.to_string_lossy().into_owned());
    }

    // Per-track normalisation: trim audio that started before video t=0, or
    // delay it with silence when the helper's capture began after the video.
    // Then the mixed/single track is padded with silence and cut to exactly
    // the video duration, so audio and video always end together (no
    // `-shortest`, which would drop video frames when the audio is shorter).
    let target = format!("apad=whole_dur={v:.3},atrim=end={v:.3},asetpts=PTS-STARTPTS");
    let mut chains: Vec<String> = Vec::new();
    for (i, f) in files.iter().enumerate() {
        let input = i + 1;
        let delta = f.duration_secs - v;
        let mut ops: Vec<String> = Vec::new();
        if delta > 0.02 {
            ops.push(format!("atrim=start={delta:.3}"));
            ops.push("asetpts=PTS-STARTPTS".into());
        } else if delta < -0.02 {
            let ms = ((-delta) * 1000.0).round().max(1.0) as i64;
            ops.push(format!("adelay={ms}:all=1"));
        }
        if files.len() == 1 {
            ops.push(target.clone());
            chains.push(format!("[{input}:a]{}[aout]", ops.join(",")));
        } else {
            if ops.is_empty() {
                ops.push("anull".into());
            }
            chains.push(format!("[{input}:a]{}[a{i}]", ops.join(",")));
        }
    }
    let filter_complex = if files.len() == 1 {
        chains.join(";")
    } else {
        let inputs: String = (0..files.len()).map(|i| format!("[a{i}]")).collect();
        let mix = format!(
            "{inputs}amix=inputs={}:duration=longest:normalize=0,{target}[aout]",
            files.len()
        );
        chains.push(mix);
        chains.join(";")
    };
    a.extend([
        "-filter_complex".into(),
        filter_complex,
        "-map".into(),
        "0:v:0".into(),
        "-map".into(),
        "[aout]".into(),
        "-c:v".into(),
        "copy".into(),
    ]);
    match format {
        RecordFormat::Mp4 => {
            a.extend([
                "-c:a".into(),
                "aac".into(),
                "-b:a".into(),
                "192k".into(),
                "-movflags".into(),
                "+faststart".into(),
            ]);
        }
        RecordFormat::WebM => {
            if has_opus {
                a.extend(["-c:a".into(), "libopus".into(), "-b:a".into(), "160k".into()]);
            } else if has_vorbis {
                a.extend(["-c:a".into(), "libvorbis".into(), "-q:a".into(), "5".into()]);
            } else {
                bail!("ffmpeg 缺少 WebM 音频编码器（需要 libopus 或 libvorbis）");
            }
        }
        RecordFormat::Gif => unreachable!("handled above"),
    }
    a.push(output.to_string_lossy().into_owned());
    Ok(a)
}

/// Run the mux step.
pub fn mux_audio(
    video: &Path,
    video_duration: f64,
    files: &[AudioFile],
    format: RecordFormat,
    output: &Path,
) -> Result<()> {
    let has_opus = crate::record::ffmpeg_has_encoder("libopus");
    let has_vorbis = crate::record::ffmpeg_has_encoder("libvorbis");
    let args = mux_args(video, video_duration, files, format, output, has_opus, has_vorbis)?;
    log::debug!("audio mux: ffmpeg {}", args.join(" "));
    let out = Command::new("ffmpeg")
        .args(&args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .output()
        .context("运行 ffmpeg 合并音频失败")?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        let err = err.trim();
        let err = if err.len() > 600 { &err[err.len() - 600..] } else { err };
        bail!(
            "ffmpeg 合并音频失败: {}",
            if err.is_empty() {
                out.status.to_string()
            } else {
                err.to_string()
            }
        );
    }
    Ok(())
}

/// List applications as `(app_name, label)` pairs for the settings GUI.
#[allow(dead_code)]
pub fn app_choices(snap: &AudioSnapshot) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = Vec::new();
    for si in &snap.sink_inputs {
        if si.corked {
            continue;
        }
        let name = si.display_name();
        if name.is_empty() || out.iter().any(|(n, _)| *n == name) {
            continue;
        }
        let media = if si.media_name.is_empty() || si.media_name == name {
            String::new()
        } else {
            format!(" — {}", si.media_name)
        };
        out.push((name.clone(), format!("{name}{media}")));
    }
    out
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    const SINKS: &str = "\
Sink #96
\tState: SUSPENDED
\tName: alsa_output.pci-0000_00_1f.3.hdmi-stereo
\tDescription: Built-in Audio Digital Stereo (HDMI)
\tDriver: PipeWire
\tMonitor Source: alsa_output.pci-0000_00_1f.3.hdmi-stereo.monitor
\tProperties:
\t\tdevice.description = \"Built-in Audio\"
Sink #97
\tState: RUNNING
\tName: bluez_output.41_42_0C_00_16_AB.1
\tDescription: WH-1000XM5
";
    const SOURCES: &str = "\
Source #96
\tState: SUSPENDED
\tName: alsa_output.pci-0000_00_1f.3.hdmi-stereo.monitor
\tDescription: Monitor of Built-in Audio Digital Stereo (HDMI)
\tMonitor of Sink: alsa_output.pci-0000_00_1f.3.hdmi-stereo
Source #100
\tState: SUSPENDED
\tName: alsa_input.pci-0000_00_1f.3.analog-stereo
\tDescription: Built-in Audio Analog Stereo
\tMonitor of Sink: n/a
";
    const SINK_INPUTS: &str = "\
Sink Input #2294
\tDriver: PipeWire
\tSink: 96
\tMute: no
\tVolume: front-left: 65536 / 100% / 0.00 dB
\tCorked: no
\tProperties:
\t\tapplication.name = \"paplay\"
\t\tmedia.name = \"/tmp/tone.wav\"
\t\tapplication.process.binary = \"paplay\"
Sink Input #3301
\tCorked: yes
\tProperties:
\t\tapplication.name = \"Firefox\"
\t\tmedia.name = \"YouTube\"
\t\tapplication.process.binary = \"firefox\"
Sink Input #3302
\tCorked: no
\tProperties:
\t\tmedia.name = \"Google Chrome\"
";

    fn snap() -> AudioSnapshot {
        AudioSnapshot {
            pactl_ok: true,
            sinks: parse_pactl_devices(SINKS, false),
            sources: parse_pactl_devices(SOURCES, true),
            default_sink: "alsa_output.pci-0000_00_1f.3.hdmi-stereo".into(),
            default_source: "alsa_output.pci-0000_00_1f.3.hdmi-stereo.monitor".into(),
            sink_inputs: parse_sink_inputs(SINK_INPUTS),
        }
    }

    fn opts(mode: AudioMode) -> AudioOptions {
        AudioOptions {
            mode,
            ..Default::default()
        }
    }

    #[test]
    fn audio_mode_parsing_and_labels() {
        assert_eq!(AudioMode::parse("off"), AudioMode::Off);
        assert_eq!(AudioMode::parse("SYSTEM"), AudioMode::System);
        assert_eq!(AudioMode::parse(" mic "), AudioMode::Mic);
        assert_eq!(AudioMode::parse("Both"), AudioMode::Both);
        assert_eq!(AudioMode::parse("bogus"), AudioMode::Off);
        assert_eq!(AudioMode::parse_strict("bogus"), None);
        assert!(AudioMode::System.wants_system() && !AudioMode::System.wants_mic());
        assert!(AudioMode::Mic.wants_mic() && !AudioMode::Mic.wants_system());
        assert!(AudioMode::Both.wants_system() && AudioMode::Both.wants_mic());
        assert!(!AudioMode::Off.wants_system() && !AudioMode::Off.wants_mic());
        for (m, s) in [
            (AudioMode::Off, "off"),
            (AudioMode::System, "system"),
            (AudioMode::Mic, "mic"),
            (AudioMode::Both, "both"),
        ] {
            assert_eq!(m.as_str(), s);
            assert_eq!(AudioMode::parse(s), m);
        }
    }

    #[test]
    fn audio_options_from_config_and_summary() {
        let mut c = Config::default();
        c.audio_mode = "both".into();
        c.system_audio_device = "sink-a".into();
        c.mic_device = "mic-a".into();
        c.audio_app = "Firefox".into();
        let o = AudioOptions::from_config(&c);
        assert_eq!(o.mode, AudioMode::Both);
        assert!(o.active());
        let s = o.summary();
        assert!(s.contains("系统声音 + 麦克风"));
        assert!(s.contains("Firefox"));
        assert!(s.contains("sink-a"));
        assert!(s.contains("mic-a"));
        assert_eq!(AudioOptions::from_config(&Config::default()).summary(), "off（不录音）");
    }

    #[test]
    fn parse_devices_reads_names_descriptions_and_monitors() {
        let sinks = parse_pactl_devices(SINKS, false);
        assert_eq!(sinks.len(), 2);
        assert_eq!(sinks[0].name, "alsa_output.pci-0000_00_1f.3.hdmi-stereo");
        assert_eq!(sinks[0].description, "Built-in Audio Digital Stereo (HDMI)");
        assert!(!sinks[0].is_monitor);
        assert_eq!(sinks[1].description, "WH-1000XM5");
        // Nested Properties lines must not confuse the parser.
        assert!(sinks.iter().all(|s| !s.description.contains("Built-in Audio\"")));

        let sources = parse_pactl_devices(SOURCES, true);
        assert_eq!(sources.len(), 2);
        assert!(sources[0].is_monitor);
        assert!(sources[0].name.ends_with(".monitor"));
        assert!(!sources[1].is_monitor);
        assert_eq!(sources[1].name, "alsa_input.pci-0000_00_1f.3.analog-stereo");
        assert_eq!(sources[1].description, "Built-in Audio Analog Stereo");

        // "Sink #" header must not match "Sink Input #".
        let mixed = parse_pactl_devices(SINK_INPUTS, false);
        assert!(mixed.is_empty());
        assert!(parse_pactl_devices("", false).is_empty());
    }

    #[test]
    fn parse_short_devices_fallback() {
        let sinks = parse_short_devices(
            "96\talsa_output.hdmi\tPipeWire\ts32le 2ch 48000Hz\tSUSPENDED\n",
            false,
        );
        assert_eq!(sinks.len(), 1);
        assert_eq!(sinks[0].name, "alsa_output.hdmi");
        assert!(!sinks[0].is_monitor);
        let srcs = parse_short_devices(
            "96\talsa_output.hdmi.monitor\tPipeWire\ts32le 2ch 48000Hz\tSUSPENDED\n7\talsa_input.mic\tPipeWire\ts16le 1ch 48000Hz\tRUNNING\n",
            true,
        );
        assert!(srcs[0].is_monitor);
        assert!(!srcs[1].is_monitor);
        assert_eq!(srcs[1].name, "alsa_input.mic");
    }

    #[test]
    fn parse_sink_inputs_extracts_apps_and_cork_state() {
        let apps = parse_sink_inputs(SINK_INPUTS);
        assert_eq!(apps.len(), 3);
        assert_eq!(apps[0].index, 2294);
        assert_eq!(apps[0].app_name, "paplay");
        assert_eq!(apps[0].media_name, "/tmp/tone.wav");
        assert_eq!(apps[0].binary, "paplay");
        assert!(!apps[0].corked);
        assert_eq!(apps[1].index, 3301);
        assert!(apps[1].corked);
        assert_eq!(apps[1].app_name, "Firefox");
        assert_eq!(apps[2].index, 3302);
        assert_eq!(apps[2].app_name, "");
        assert_eq!(apps[2].display_name(), "Google Chrome");
        assert_eq!(apps[2].display_label(), "Google Chrome");
        assert_eq!(apps[0].display_label(), "paplay — /tmp/tone.wav");
    }

    #[test]
    fn snapshot_helpers_list_mics_and_playing_apps() {
        let s = snap();
        let mics = s.mic_sources();
        assert_eq!(mics.len(), 1);
        assert_eq!(mics[0].name, "alsa_input.pci-0000_00_1f.3.analog-stereo");
        // Corked Firefox is not listed as playing; mixed app streams dedup by name.
        let apps = s.playing_apps();
        assert_eq!(apps, vec!["paplay".to_string(), "Google Chrome".to_string()]);
        assert_eq!(
            app_choices(&s),
            vec![
                ("paplay".to_string(), "paplay — /tmp/tone.wav".to_string()),
                ("Google Chrome".to_string(), "Google Chrome".to_string()),
            ]
        );
    }

    #[test]
    fn plan_off_is_empty() {
        assert!(plan_tracks(&opts(AudioMode::Off), &snap()).unwrap().is_empty());
    }

    #[test]
    fn plan_system_default_and_explicit_devices() {
        let s = snap();
        // Default: monitor of the default sink.
        let t = plan_tracks(&opts(AudioMode::System), &s).unwrap();
        assert_eq!(t.len(), 1);
        assert_eq!(
            t[0].source,
            TrackSource::Source("alsa_output.pci-0000_00_1f.3.hdmi-stereo.monitor".into())
        );
        assert_eq!(t[0].label, "系统声音");

        // Explicit sink name -> its monitor.
        let mut o = opts(AudioMode::System);
        o.system_device = "bluez_output.41_42_0C_00_16_AB.1".into();
        let t = plan_tracks(&o, &s).unwrap();
        assert_eq!(
            t[0].source,
            TrackSource::Source("bluez_output.41_42_0C_00_16_AB.1.monitor".into())
        );

        // Explicit monitor source.
        o.system_device = "alsa_output.pci-0000_00_1f.3.hdmi-stereo.monitor".into();
        let t = plan_tracks(&o, &s).unwrap();
        assert_eq!(t[0].source, t[0].source.clone());
        assert_eq!(
            t[0].source,
            TrackSource::Source("alsa_output.pci-0000_00_1f.3.hdmi-stereo.monitor".into())
        );

        // Explicit arbitrary non-monitor source is accepted as a source.
        o.system_device = "alsa_input.pci-0000_00_1f.3.analog-stereo".into();
        assert!(plan_tracks(&o, &s).is_ok());

        // Nonexistent device -> explicit error listing what exists.
        o.system_device = "no_such_sink".into();
        let err = format!("{:#}", plan_tracks(&o, &s).unwrap_err());
        assert!(err.contains("不存在"), "{err}");
        assert!(err.contains("可用输出"), "{err}");

        // Missing monitor source is reported.
        let mut bad = s.clone();
        bad.default_sink = "ghost_sink".into();
        let err = format!("{:#}", plan_tracks(&opts(AudioMode::System), &bad).unwrap_err());
        assert!(err.contains("ghost_sink.monitor"), "{err}");
    }

    #[test]
    fn plan_without_pactl_is_explicit() {
        let s = AudioSnapshot::default(); // pactl_ok = false
        let err = format!("{:#}", plan_tracks(&opts(AudioMode::System), &s).unwrap_err());
        assert!(err.contains("pactl"), "{err}");
    }

    #[test]
    fn plan_mic_requires_real_input_device() {
        let s = snap();
        // Default source is the monitor -> must fail, never silently record system audio.
        let err = format!("{:#}", plan_tracks(&opts(AudioMode::Mic), &s).unwrap_err());
        assert!(err.contains("回环"), "{err}");
        assert!(err.contains("monitor"), "{err}");

        // Explicit real input works.
        let mut o = opts(AudioMode::Mic);
        o.mic_device = "alsa_input.pci-0000_00_1f.3.analog-stereo".into();
        let t = plan_tracks(&o, &s).unwrap();
        assert_eq!(
            t[0].source,
            TrackSource::Source("alsa_input.pci-0000_00_1f.3.analog-stereo".into())
        );
        assert_eq!(t[0].label, "麦克风");

        // Explicit monitor as mic -> rejected.
        o.mic_device = "alsa_output.pci-0000_00_1f.3.hdmi-stereo.monitor".into();
        let err = format!("{:#}", plan_tracks(&o, &s).unwrap_err());
        assert!(err.contains("回环"), "{err}");

        // Explicit nonexistent mic -> rejected.
        o.mic_device = "alsa_input.usb.nope".into();
        let err = format!("{:#}", plan_tracks(&o, &s).unwrap_err());
        assert!(err.contains("不存在"), "{err}");

        // A real default source is used when mic_device is empty.
        let mut with_mic = s.clone();
        with_mic.default_source = "alsa_input.pci-0000_00_1f.3.analog-stereo".into();
        let t = plan_tracks(&opts(AudioMode::Mic), &with_mic).unwrap();
        assert_eq!(
            t[0].source,
            TrackSource::Source("alsa_input.pci-0000_00_1f.3.analog-stereo".into())
        );
    }

    #[test]
    fn plan_both_mixes_system_and_mic() {
        let s = snap();
        let mut o = opts(AudioMode::Both);
        o.mic_device = "alsa_input.pci-0000_00_1f.3.analog-stereo".into();
        let t = plan_tracks(&o, &s).unwrap();
        assert_eq!(t.len(), 2);
        assert_eq!(t[0].label, "系统声音");
        assert_eq!(t[1].label, "麦克风");
        assert!(matches!(t[0].source, TrackSource::Source(ref s) if s.ends_with(".monitor")));
        // Without a real mic, Both fails explicitly instead of dropping the mic.
        let err = format!("{:#}", plan_tracks(&opts(AudioMode::Both), &s).unwrap_err());
        assert!(err.contains("麦克风"), "{err}");
    }

    #[test]
    fn plan_per_app_selects_only_playing_matching_streams() {
        let s = snap();
        let mut o = opts(AudioMode::System);
        o.app = "paplay".into();
        let t = plan_tracks(&o, &s).unwrap();
        assert_eq!(t.len(), 1);
        assert_eq!(t[0].source, TrackSource::MonitorStream(2294));
        assert!(t[0].label.contains("paplay"));

        // media.name also matches; case-insensitive substring.
        o.app = "google".into();
        let t = plan_tracks(&o, &s).unwrap();
        assert_eq!(t[0].source, TrackSource::MonitorStream(3302));

        // Binary name matches too.
        o.app = "FIREFOX".into();
        let err = format!("{:#}", plan_tracks(&o, &s).unwrap_err());
        assert!(err.contains("暂停"), "{err}");

        // Completely unknown app -> "not playing" error, never silence.
        o.app = "Spotify".into();
        let err = format!("{:#}", plan_tracks(&o, &s).unwrap_err());
        assert!(err.contains("没有找到正在播放音频的应用"), "{err}");
        assert!(err.contains("Spotify"), "{err}");
    }

    #[test]
    fn plan_per_app_with_both_keeps_mic_and_app_track() {
        let s = snap();
        let mut o = opts(AudioMode::Both);
        o.app = "paplay".into();
        o.mic_device = "alsa_input.pci-0000_00_1f.3.analog-stereo".into();
        let t = plan_tracks(&o, &s).unwrap();
        assert_eq!(t.len(), 2);
        assert_eq!(t[0].source, TrackSource::MonitorStream(2294));
        assert_eq!(t[1].label, "麦克风");

        // Per-app selection does not affect the mic rule: a missing mic still errors.
        let mut o2 = opts(AudioMode::Both);
        o2.app = "paplay".into();
        assert!(plan_tracks(&o2, &s).is_err());
    }

    #[test]
    fn plan_multiple_streams_of_same_app_all_captured() {
        let mut s = snap();
        s.sink_inputs.push(AppStream {
            index: 4000,
            app_name: "firefox".into(),
            media_name: "Tab 2".into(),
            binary: "firefox".into(),
            corked: false,
        });
        s.sink_inputs.push(AppStream {
            index: 4001,
            app_name: "Firefox".into(),
            media_name: "Tab 3".into(),
            binary: "firefox".into(),
            corked: false,
        });
        let mut o = opts(AudioMode::System);
        o.app = "firefox".into();
        let t = plan_tracks(&o, &s).unwrap();
        assert_eq!(t.len(), 2);
        assert_eq!(t[0].source, TrackSource::MonitorStream(4000));
        assert_eq!(t[1].source, TrackSource::MonitorStream(4001));
    }

    #[test]
    fn verify_monitor_link_checks_actual_graph_links() {
        let dump: serde_json::Value = serde_json::json!([
            {"id": 47, "type": "PipeWire:Interface:Node", "info": {"props": {
                "media.class": "Stream/Input/Audio", "application.name": "parecord",
                "media.name": "wayrecording-audio-0"}}},
            {"id": 107, "type": "PipeWire:Interface:Node", "info": {"props": {
                "media.class": "Stream/Output/Audio", "application.name": "paplay",
                "object.serial": 2892}}},
            {"id": 56, "type": "PipeWire:Interface:Node", "info": {"props": {
                "media.class": "Audio/Sink", "object.serial": 96}}},
            {"id": 200, "type": "PipeWire:Interface:Link", "info": {
                "output-node-id": 107, "input-node-id": 47}},
            {"id": 201, "type": "PipeWire:Interface:Link", "info": {
                "output-node-id": 107, "input-node-id": 56}}
        ]);
        assert!(verify_monitor_link(&dump, "wayrecording-audio-0", 2892));
        // Wrong serial -> sink-input node not found.
        assert!(!verify_monitor_link(&dump, "wayrecording-audio-0", 9999));
        // Wrong stream name -> capture node not found.
        assert!(!verify_monitor_link(&dump, "wayrecording-audio-1", 2892));

        // Fallback case: parecord ended up linked to the sink monitor instead
        // of the application node -> must be rejected.
        let fallback: serde_json::Value = serde_json::json!([
            {"id": 47, "type": "PipeWire:Interface:Node", "info": {"props": {
                "media.class": "Stream/Input/Audio", "application.name": "parecord",
                "media.name": "wayrecording-audio-0"}}},
            {"id": 107, "type": "PipeWire:Interface:Node", "info": {"props": {
                "media.class": "Stream/Output/Audio", "object.serial": 2892}}},
            {"id": 200, "type": "PipeWire:Interface:Link", "info": {
                "output-node-id": 96, "input-node-id": 47}}
        ]);
        assert!(!verify_monitor_link(&fallback, "wayrecording-audio-0", 2892));
        assert!(!verify_monitor_link(&serde_json::json!({}), "x", 1));
    }

    fn fake_files(n: usize) -> Vec<AudioFile> {
        fake_files_with(n, &[2.0; 4])
    }

    fn fake_files_with(n: usize, durations: &[f64]) -> Vec<AudioFile> {
        (0..n)
            .map(|i| AudioFile {
                label: format!("track {i}"),
                path: PathBuf::from(format!("/tmp/a{i}.wav")),
                duration_secs: durations.get(i).copied().unwrap_or(2.0),
            })
            .collect()
    }

    #[test]
    fn mux_args_single_mp4_and_webm() {
        let files = fake_files(1);
        let a = mux_args(
            Path::new("/tmp/v.mp4"),
            2.0,
            &files,
            RecordFormat::Mp4,
            Path::new("/tmp/out.mp4"),
            true,
            true,
        )
        .unwrap();
        let joined = a.join(" ");
        assert!(a.starts_with(&["-hide_banner".to_string(), "-loglevel".to_string()]));
        assert!(joined.contains("-i /tmp/v.mp4 -i /tmp/a0.wav"));
        assert!(joined.contains("-filter_complex [1:a]apad=whole_dur=2.000,atrim=end=2.000,asetpts=PTS-STARTPTS[aout]"));
        assert!(joined.contains("-map 0:v:0 -map [aout]"));
        assert!(joined.contains("-c:v copy"));
        assert!(joined.contains("-c:a aac -b:a 192k"));
        assert!(joined.contains("-movflags +faststart"));
        assert!(joined.ends_with("/tmp/out.mp4"));
        assert!(!joined.contains("-shortest"));
        assert!(!joined.contains("-ss "));

        let w = mux_args(
            Path::new("/tmp/v.webm"),
            2.0,
            &files,
            RecordFormat::WebM,
            Path::new("/tmp/out.webm"),
            true,
            true,
        )
        .unwrap()
        .join(" ");
        assert!(w.contains("-c:a libopus -b:a 160k"));
        assert!(!w.contains("+faststart"));

        // libopus missing -> libvorbis fallback; both missing -> error.
        let v = mux_args(
            Path::new("/tmp/v.webm"),
            2.0,
            &files,
            RecordFormat::WebM,
            Path::new("/tmp/out.webm"),
            false,
            true,
        )
        .unwrap()
        .join(" ");
        assert!(v.contains("-c:a libvorbis"));
        assert!(
            mux_args(
                Path::new("/tmp/v.webm"),
                2.0,
                &files,
                RecordFormat::WebM,
                Path::new("/tmp/out.webm"),
                false,
                false
            )
            .is_err()
        );
        assert!(
            mux_args(
                Path::new("/tmp/v.gif"),
                2.0,
                &files,
                RecordFormat::Gif,
                Path::new("/tmp/out.gif"),
                true,
                true
            )
            .is_err()
        );
        assert!(
            mux_args(
                Path::new("/tmp/v.mp4"),
                2.0,
                &[],
                RecordFormat::Mp4,
                Path::new("/tmp/out.mp4"),
                true,
                true
            )
            .is_err()
        );
        // Invalid video duration is rejected.
        assert!(
            mux_args(
                Path::new("/tmp/v.mp4"),
                0.0,
                &files,
                RecordFormat::Mp4,
                Path::new("/tmp/out.mp4"),
                true,
                true
            )
            .is_err()
        );
    }

    #[test]
    fn mux_args_mixes_multiple_tracks_and_aligns_durations() {
        // Track 0 is 0.4s longer than the video (trim its start); track 1 is
        // 0.15s shorter (pad the beginning with silence via adelay).
        let files = fake_files_with(2, &[2.4, 1.85]);
        let a = mux_args(
            Path::new("/tmp/v.mp4"),
            2.0,
            &files,
            RecordFormat::Mp4,
            Path::new("/tmp/out.mp4"),
            true,
            true,
        )
        .unwrap();
        let joined = a.join(" ");
        assert!(joined.contains("-i /tmp/v.mp4 -i /tmp/a0.wav -i /tmp/a1.wav"));
        assert!(joined.contains(
            "[1:a]atrim=start=0.400,asetpts=PTS-STARTPTS[a0];[2:a]adelay=150:all=1[a1];[a0][a1]amix=inputs=2:duration=longest:normalize=0,apad=whole_dur=2.000,atrim=end=2.000,asetpts=PTS-STARTPTS[aout]"
        ));
        assert!(joined.contains("-map 0:v:0 -map [aout]"));
        assert!(!joined.contains("-map 1:a:0"));
        assert!(!joined.contains("-shortest"));
    }

    #[test]
    fn mux_args_three_tracks() {
        let files = fake_files(3);
        let joined = mux_args(
            Path::new("/tmp/v.webm"),
            2.0,
            &files,
            RecordFormat::WebM,
            Path::new("/tmp/out.webm"),
            true,
            true,
        )
        .unwrap()
        .join(" ");
        assert!(joined.contains(
            "[1:a]anull[a0];[2:a]anull[a1];[3:a]anull[a2];[a0][a1][a2]amix=inputs=3:duration=longest:normalize=0,apad=whole_dur=2.000,atrim=end=2.000,asetpts=PTS-STARTPTS[aout]"
        ));
    }

    #[test]
    fn wav_duration_parses_riff_header() {
        // 48000 Hz * 2 ch * 2 bytes = 192000 bytes/s. 1.5 s -> 288000 bytes.
        let dir = std::env::temp_dir().join(format!("wr-wavtest-{}", std::process::id()));
        let _ = fs::create_dir_all(&dir);
        let path = dir.join("t.wav");
        let data = vec![0u8; 288_000];
        let mut buf: Vec<u8> = Vec::new();
        buf.extend_from_slice(b"RIFF");
        buf.extend_from_slice(&((36 + data.len()) as u32).to_le_bytes());
        buf.extend_from_slice(b"WAVEfmt ");
        buf.extend_from_slice(&16u32.to_le_bytes());
        buf.extend_from_slice(&1u16.to_le_bytes()); // PCM
        buf.extend_from_slice(&2u16.to_le_bytes()); // channels
        buf.extend_from_slice(&48000u32.to_le_bytes());
        buf.extend_from_slice(&192_000u32.to_le_bytes());
        buf.extend_from_slice(&4u16.to_le_bytes());
        buf.extend_from_slice(&16u16.to_le_bytes());
        buf.extend_from_slice(b"data");
        buf.extend_from_slice(&(data.len() as u32).to_le_bytes());
        buf.extend_from_slice(&data);
        fs::write(&path, &buf).unwrap();
        let d = wav_duration_secs(&path).unwrap();
        assert!((d - 1.5).abs() < 1e-6, "got {d}");
        let _ = fs::remove_dir_all(&dir);
    }
}
