//! wayrecording — Wayland-native screen recorder.
//!
//! Subcommands: `record` (foreground CLI), `settings` (GTK3 GUI), `daemon`
//! (tray + global shortcut + IPC), `start` / `stop` (manage the daemon),
//! `doctor`, `config`, `autostart`.

mod audio;
mod config;
mod hotkeys;
mod ipc;
mod notify;
mod record;
mod settings_ui;
mod tray;

use anyhow::{Context, Result, anyhow, bail};
use audio::{AudioMode, AudioOptions};
use clap::{Args, Parser, Subcommand};
use config::Config;
use record::{RecordFormat, RecordOptions};
use std::io::Write;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::mpsc::{self, Sender};
use std::time::{Duration, Instant};

const LOG_DEFAULT_FILTER: &str = "info,zbus=warn,pipewire=warn,libspa=warn,tracing=warn";

#[derive(Parser, Debug)]
#[command(
    name = "wayrecording",
    version,
    about = "Wayland 原生录屏工具（XDG Portal ScreenCast + PipeWire + ffmpeg；GTK 设置 / 托盘 / 全局快捷键 / 守护进程）",
    long_about = "wayrecording 是一个独立的 Wayland 录屏工具：\n\
                  通过 XDG Desktop Portal ScreenCast 授权并采集 PipeWire 画面，用 ffmpeg 编码为 MP4 / WebM / GIF；\n\
                  支持系统声音、麦克风、分应用音频、延迟开始、托盘图标、全局快捷键与 GTK3 设置界面。\n\
                  配置保存在 ~/.config/wayrecording/config.toml（与 WayPin 完全独立）。",
    arg_required_else_help = true
)]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand, Debug)]
enum Commands {
    /// 录制屏幕（前台运行，Ctrl+C 结束；--stop 可停止守护进程或独立录制）
    Record(RecordArgs),
    /// 打开 GTK3 设置界面（不依赖守护进程）
    Settings,
    /// 前台运行守护进程（托盘 + 全局快捷键 + IPC）
    Daemon,
    /// 在后台启动守护进程（优先 systemd-run --user，失败则分离进程）
    Start,
    /// 停止后台守护进程（若正在录制会先停止并保存录制）
    Stop,
    /// 诊断运行环境（ffmpeg 编码器、音频设备、应用、配置、工具）
    Doctor,
    /// 打印当前配置（TOML）
    Config,
    /// 开机自启：on / off（写入 ~/.config/autostart/wayrecording.desktop）
    Autostart {
        /// on 或 off
        state: String,
    },
}

#[derive(Args, Debug, Clone)]
struct RecordArgs {
    /// 输出文件路径（默认按配置的保存目录与文件名模板生成；扩展名决定格式）
    #[arg(short, long, value_name = "PATH")]
    output: Option<String>,
    /// 容器格式：mp4 | webm | gif（默认跟随配置或输出扩展名）
    #[arg(long, value_name = "mp4|webm|gif")]
    format: Option<String>,
    /// 帧率 1–120（默认跟随配置，30）
    #[arg(long, value_name = "FPS")]
    fps: Option<u32>,
    /// 录制时长（秒）；省略则录制到 Ctrl+C / --stop / 再次按快捷键
    #[arg(long, value_name = "SECONDS")]
    duration: Option<f64>,
    /// 裁剪区域 X,Y,W,H（逻辑工作区坐标，例如 100,100,1280,720）
    #[arg(long, value_name = "X,Y,W,H")]
    region: Option<String>,
    /// 不在视频中嵌入鼠标指针
    #[arg(long)]
    no_cursor: bool,
    /// 录制声音：off | system | mic | both（默认跟随配置）
    #[arg(long, value_name = "MODE")]
    audio: Option<String>,
    /// 系统声音输出设备（sink 名或 monitor 源名；默认跟随配置，空=默认输出）
    #[arg(long = "system-device", value_name = "NAME")]
    system_device: Option<String>,
    /// 麦克风输入设备（source 名；默认跟随配置，空=默认输入）
    #[arg(long = "mic-device", value_name = "NAME")]
    mic_device: Option<String>,
    /// 分应用音频：只录制该应用的声音（application.name / media.name；空=全部系统声音）
    #[arg(long = "audio-app", value_name = "APP")]
    audio_app: Option<String>,
    /// 延迟开始秒数 0–60（门户授权完成后开始计时，期间可取消）
    #[arg(long, value_name = "SECONDS")]
    delay: Option<u32>,
    /// 停止正在进行的录制（守护进程录制走 IPC；独立录制走 PID 信号）
    #[arg(long)]
    stop: bool,
}

fn main() {
    let cli = Cli::parse();
    init_logging();
    if let Err(e) = run(cli.command) {
        eprintln!("错误: {e:#}");
        std::process::exit(1);
    }
}

fn init_logging() {
    let _ = env_logger::Builder::from_env(
        env_logger::Env::default().default_filter_or(LOG_DEFAULT_FILTER),
    )
    .format_timestamp_millis()
    .try_init();
}

fn run(cmd: Commands) -> Result<()> {
    match cmd {
        Commands::Record(args) => run_record_cli(args),
        Commands::Settings => settings_ui::run().context("打开设置界面失败"),
        Commands::Daemon => run_daemon_foreground(),
        Commands::Start => {
            if ipc::is_running() {
                println!("WayRecording 守护进程已在运行");
                return Ok(());
            }
            start_daemon_detached()?;
            wait_for_daemon(160)?;
            println!("WayRecording 守护进程已启动（后台运行）");
            Ok(())
        }
        Commands::Stop => {
            if !ipc::is_running() {
                println!("WayRecording 守护进程未运行");
                return Ok(());
            }
            let reply = ipc::send("quit")?;
            // Wait briefly for the socket to disappear so a following `start`
            // does not race with the exiting daemon.
            let deadline = Instant::now() + Duration::from_secs(3);
            while ipc::is_running() && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(40));
            }
            if reply.trim().is_empty() {
                println!("WayRecording 守护进程已停止");
            } else {
                println!("WayRecording 守护进程已停止（{reply}）");
            }
            Ok(())
        }
        Commands::Doctor => doctor(),
        Commands::Config => {
            let path = config::config_path();
            let cfg = Config::load();
            println!("# {}", path.display());
            print!("{}", toml::to_string_pretty(&cfg)?);
            Ok(())
        }
        Commands::Autostart { state } => {
            let on = match state.trim().to_ascii_lowercase().as_str() {
                "on" | "1" | "true" | "enable" | "yes" => true,
                "off" | "0" | "false" | "disable" | "no" => false,
                _ => bail!("用法: wayrecording autostart on|off"),
            };
            let v = config::set_autostart(on)?;
            println!(
                "开机自启: {}（{}）",
                if v { "已开启" } else { "已关闭" },
                config::autostart_path().display()
            );
            Ok(())
        }
    }
}

// ---------------------------------------------------------------------------
// `record` CLI
// ---------------------------------------------------------------------------

struct RecordPidGuard(PathBuf);

impl Drop for RecordPidGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// Force the output path extension to match the chosen container format, so
/// ffmpeg's muxer selection (`-o out.gif --format gif` etc.) and the file's
/// real contents always agree.
fn ensure_output_ext(path: PathBuf, fmt: RecordFormat) -> PathBuf {
    match path.extension().and_then(|e| e.to_str()) {
        Some(ext) if ext.eq_ignore_ascii_case(fmt.ext()) => path,
        _ => {
            let mut p = path;
            p.set_extension(fmt.ext());
            p
        }
    }
}

fn stop_recording_cli() -> Result<()> {
    let mut signaled = false;
    let pid_path = config::record_pid_path();
    if let Ok(text) = std::fs::read_to_string(&pid_path) {
        if let Ok(pid) = text.trim().parse::<i32>() {
            if pid > 1 && pid != std::process::id() as i32 {
                // Only signal when the pid still looks like one of ours;
                // SIGTERM on a recycled pid would be bad. /proc/<pid>/comm is
                // checked when readable.
                let comm = std::fs::read_to_string(format!("/proc/{pid}/comm"))
                    .unwrap_or_default();
                if comm.trim().starts_with("wayrecording") {
                    if unsafe { libc::kill(pid, libc::SIGTERM) } == 0 {
                        signaled = true;
                        println!("已向独立录制进程（PID {pid}）发送停止请求");
                    }
                } else {
                    log::debug!("stale record pid file (pid {pid}, comm {comm:?}); ignoring");
                }
            }
        }
    }
    if ipc::is_running() {
        match ipc::send("record-stop") {
            Ok(reply) => {
                println!("{}", reply);
                // "当前没有正在进行的录制" is not a stop request.
                if record::is_recording() || reply.contains("停止") {
                    signaled = true;
                }
            }
            Err(e) => log::warn!("IPC record-stop failed: {e:#}"),
        }
    }
    if !signaled {
        println!("没有正在进行的录制");
    }
    Ok(())
}

fn run_record_cli(args: RecordArgs) -> Result<()> {
    if args.stop {
        return stop_recording_cli();
    }

    let cfg = Config::load();

    // Format: --format > output extension > config.
    let fmt = match args.format.as_deref() {
        Some(f) => RecordFormat::parse(f)
            .ok_or_else(|| anyhow!("不支持的录制格式: {f}（可选 mp4 | webm | gif）"))?,
        None => match args.output.as_deref() {
            Some(p) => RecordFormat::from_path(Path::new(p))
                .unwrap_or_else(|| RecordFormat::from_config(&cfg.format)),
            None => RecordFormat::from_config(&cfg.format),
        },
    };

    let out_path = match args.output.as_deref() {
        Some(p) => {
            let wanted = config::expand_tilde(p);
            let fixed = ensure_output_ext(wanted.clone(), fmt);
            if fixed != wanted {
                eprintln!(
                    "提示: 输出扩展名与格式 {} 不一致，已改为 {}",
                    fmt.ext(),
                    fixed.display()
                );
            }
            fixed
        }
        None => config::unique_output_path(
            &cfg.output_dir_path(),
            &cfg.filename_template,
            fmt.ext(),
        ),
    };

    let fps = args.fps.unwrap_or(cfg.fps);
    if !(1..=record::MAX_FPS).contains(&fps) {
        bail!("帧率需在 1–{} 之间，收到 {fps}", record::MAX_FPS);
    }
    if let Some(d) = args.duration {
        if !(d.is_finite() && d > 0.0) {
            bail!("录制时长（--duration）必须大于 0 秒，收到 {d}");
        }
    }
    let delay = args.delay.unwrap_or(cfg.delay_secs);
    if delay > config::MAX_DELAY_SECS {
        bail!(
            "延迟开始（--delay）需在 0–{} 秒之间，收到 {delay}",
            config::MAX_DELAY_SECS
        );
    }

    // Audio: start from config, then apply CLI overrides.
    let mut audio_opts = AudioOptions::from_config(&cfg);
    if let Some(m) = args.audio.as_deref() {
        audio_opts.mode = AudioMode::parse_strict(m)
            .ok_or_else(|| anyhow!("不支持的音频模式: {m}（可选 off | system | mic | both）"))?;
    }
    if let Some(v) = args.system_device.as_deref() {
        audio_opts.system_device = v.trim().to_string();
    }
    if let Some(v) = args.mic_device.as_deref() {
        audio_opts.mic_device = v.trim().to_string();
    }
    if let Some(v) = args.audio_app.as_deref() {
        audio_opts.app = v.trim().to_string();
    }

    let opts = RecordOptions {
        output: out_path.clone(),
        format: fmt,
        fps,
        duration: args.duration,
        region: match args.region.as_deref() {
            Some(r) => Some(record::parse_region(r)?),
            None => None,
        },
        cursor: !args.no_cursor,
        audio: audio_opts.clone(),
        delay_secs: delay,
    };

    let audio_desc = if fmt == RecordFormat::Gif && audio_opts.active() {
        format!("GIF 不支持音频，已忽略音频设置（{}）", audio_opts.summary())
    } else {
        audio_opts.summary()
    };

    record::install_signal_handlers();
    let pid_path = config::record_pid_path();
    if let Some(parent) = pid_path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let _ = std::fs::write(&pid_path, format!("{}\n", std::process::id()));
    let _pid_guard = RecordPidGuard(pid_path);

    eprintln!(
        "准备录制 {}（{} fps，音频：{}，延迟：{} 秒，{}）→ {}",
        fmt.label(),
        opts.fps,
        audio_desc,
        opts.delay_secs,
        match opts.duration {
            Some(d) => format!("{d:.1} 秒"),
            None => "按 Ctrl+C 或 wayrecording record --stop 停止".into(),
        },
        out_path.display()
    );
    let sum = match record::record_blocking(&opts, &record::CliReporter) {
        Ok(sum) => sum,
        Err(e) if format!("{e:#}").contains("录制已取消") => {
            println!("已取消录制");
            return Ok(());
        }
        Err(e) => return Err(e),
    };
    println!(
        "已保存 {}（{}，{}×{}，{} fps，{:.2} 秒，{} 帧，丢弃 {}）",
        sum.output.display(),
        sum.format.label(),
        sum.width,
        sum.height,
        sum.fps,
        sum.elapsed,
        sum.frames,
        sum.dropped
    );
    if !sum.audio.is_empty() {
        println!("音频轨: {}", sum.audio.join(" + "));
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Daemon
// ---------------------------------------------------------------------------

/// Commands that are routed through the daemon's main loop as
/// `(command, reply_channel)` pairs. Handlers block on the reply channel
/// while the main loop executes the command.
type DaemonTx = Sender<(String, Sender<String>)>;

fn send_and_wait(tx: &DaemonTx, cmd: &str, timeout: Duration) -> String {
    let (reply_tx, reply_rx) = mpsc::channel::<String>();
    if tx.send((cmd.to_string(), reply_tx)).is_err() {
        return "ERR 守护进程正在退出".into();
    }
    match reply_rx.recv_timeout(timeout) {
        Ok(r) => r,
        Err(_) => "ERR 守护进程响应超时".into(),
    }
}

fn fire_and_forget(tx: &DaemonTx, cmd: &str) {
    let (reply_tx, _reply_rx) = mpsc::channel::<String>();
    let _ = tx.send((cmd.to_string(), reply_tx));
}

fn format_result(res: std::result::Result<String, String>) -> String {
    match res {
        Ok(msg) => format!("OK {msg}"),
        Err(msg) => format!("ERR {msg}"),
    }
}

/// Stop the active recording (if any) and wait for it to finish writing.
fn stop_recording_and_wait() -> bool {
    if !record::is_recording() {
        return true;
    }
    record::request_stop();
    let started = Instant::now();
    while record::is_recording() {
        let elapsed = started.elapsed();
        if elapsed > Duration::from_secs(15) {
            break;
        }
        // While the portal dialog / delay is pending there is nothing to
        // finalize; give the cancelled Start a moment, then let the process
        // exit without waiting for the full finalize budget.
        if record::phase() == 0 && elapsed > Duration::from_secs(3) {
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    !record::is_recording()
}

fn toggle_recording() -> std::result::Result<String, String> {
    if record::is_recording() {
        if record::phase() == 2 {
            return Err("正在保存录制结果，请稍候再试".into());
        }
        record::request_stop();
        return Ok("已请求停止录制".into());
    }
    // Re-read the config at every recording start: changes saved from the
    // settings GUI apply without restarting the daemon.
    let cfg = Config::load();
    let opts = RecordOptions::from_config(&cfg);
    let msg = format!(
        "开始录制 → {}（{}，{} fps，音频：{}，延迟 {} 秒）",
        opts.output.display(),
        opts.format.label(),
        opts.fps,
        if opts.format == RecordFormat::Gif && opts.audio.active() {
            "GIF 不支持音频，已忽略".to_string()
        } else {
            opts.audio.summary()
        },
        opts.delay_secs
    );
    record::spawn_daemon_recording(&cfg, opts).map_err(|e| format!("{e:#}"))?;
    Ok(msg)
}

fn stop_recording_command() -> std::result::Result<String, String> {
    if !record::is_recording() {
        return Ok("当前没有正在进行的录制".into());
    }
    if record::phase() == 2 {
        return Err("正在保存录制结果，请稍候".into());
    }
    record::request_stop();
    Ok("已请求停止录制".into())
}

/// Launch the GTK settings window as an independent detached process so the
/// daemon's main loop and command handling are never blocked by the GUI.
fn spawn_settings_window() -> Result<()> {
    let exe = config::current_exe();
    let mut cmd = Command::new(&exe);
    cmd.arg("settings")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    unsafe {
        cmd.pre_exec(|| {
            libc::setsid();
            Ok(())
        });
    }
    let child = cmd
        .spawn()
        .with_context(|| format!("启动设置窗口 {}", exe.display()))?;
    log::info!("settings window spawned (pid {})", child.id());
    Ok(())
}

fn run_daemon_command(cmd: &str) -> std::result::Result<String, String> {
    match cmd.trim() {
        "record" => toggle_recording(),
        "record-stop" => stop_recording_command(),
        "settings" => spawn_settings_window().map(|_| "已打开设置窗口".to_string()).map_err(|e| format!("{e:#}")),
        "quit" => {
            let stopped = stop_recording_and_wait();
            if stopped {
                Ok("录制已停止，正在退出".into())
            } else {
                Ok("正在退出（录制仍在收尾）".into())
            }
        }
        other => Err(format!("未知命令: {other}（可用: record / record-stop / settings / quit / ping）")),
    }
}

fn run_daemon_foreground() -> Result<()> {
    if ipc::is_running() {
        bail!("WayRecording 守护进程已经在运行");
    }
    let cfg = Config::load();
    log::info!(
        "wayrecording {} starting daemon (config: {}; hotkey={})",
        env!("CARGO_PKG_VERSION"),
        config::config_path().display(),
        cfg.hotkey_record
    );

    // Main-loop command channel: all state-changing commands (tray, hotkey,
    // IPC) are executed on this thread in order.
    let (tx, rx) = mpsc::channel::<(String, Sender<String>)>();

    // IPC server: reply synchronously to CLI clients.
    let ipc_tx = tx.clone();
    ipc::spawn_server(move |cmd| send_and_wait(&ipc_tx, cmd, Duration::from_secs(20)))
        .context("启动 IPC 服务失败")?;

    // Tray icon.
    let tray_tx = tx.clone();
    let on_tray: Arc<dyn Fn(&str) + Send + Sync> = Arc::new(move |cmd: &str| {
        fire_and_forget(&tray_tx, cmd);
    });
    match tray::spawn(on_tray) {
        Ok(handle) => {
            // The ksni service thread owns the tray; keep its handle alive
            // for the lifetime of the process.
            std::mem::forget(handle);
            log::info!("tray icon registered");
        }
        Err(e) => log::warn!("tray unavailable (托盘不可用): {e:#}"),
    }

    // Global shortcut via the XDG portal (bound once at daemon start).
    let hk_tx = tx.clone();
    let on_hk: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
        fire_and_forget(&hk_tx, "record");
    });
    hotkeys::spawn(cfg.hotkey_record.clone(), on_hk);

    log::info!("daemon ready");
    for (cmd, reply) in rx {
        log::debug!("daemon command: {cmd}");
        let quitting = cmd == "quit";
        let res = run_daemon_command(&cmd);
        if let Err(msg) = &res {
            log::warn!("daemon command `{cmd}` failed: {msg}");
        }
        let reply_text = format_result(res);
        // Tray/hotkey senders drop their receiver, so this may fail; the IPC
        // sender waits for exactly this reply.
        let _ = reply.send(reply_text);
        if quitting {
            break;
        }
    }
    ipc::cleanup();
    log::info!("daemon stopped");
    Ok(())
}

/// Wait until the daemon's IPC socket answers.
fn wait_for_daemon(tries: usize) -> Result<()> {
    for _ in 0..tries {
        if ipc::is_running() {
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    bail!(
        "守护进程未能启动，查看日志: {}（systemd-run 启动时用 journalctl --user -u app-wayrecording 查看）",
        config::daemon_log_path().display()
    )
}

/// Start `wayrecording daemon` in the background. Prefer a transient systemd
/// user service `app-wayrecording.service`: the XDG portal derives the app id
/// from the unit name, so the daemon is treated as `wayrecording` (own restore
/// tokens). Falls back to a detached spawn logging to
/// `$XDG_RUNTIME_DIR/wayrecording/daemon.log`.
fn start_daemon_detached() -> Result<()> {
    let exe = config::current_exe();
    let log_path = config::daemon_log_path();
    if let Some(parent) = log_path.parent() {
        std::fs::create_dir_all(parent).ok();
    }
    let rust_log = std::env::var("RUST_LOG").unwrap_or_else(|_| LOG_DEFAULT_FILTER.to_string());

    let has_systemd = Command::new("systemd-run")
        .arg("--version")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false);
    if has_systemd && std::env::var_os("DBUS_SESSION_BUS_ADDRESS").is_some() {
        let out = Command::new("systemd-run")
            .args([
                "--user",
                "--unit=app-wayrecording",
                "--collect",
                "--service-type=simple",
                "--description=WayRecording screen recorder daemon",
            ])
            .arg(format!("--setenv=RUST_LOG={rust_log}"))
            .arg(&exe)
            .arg("daemon")
            .stdin(Stdio::null())
            .output();
        match out {
            Ok(o) if o.status.success() => {
                log::debug!("started daemon via systemd-run (app-wayrecording.service)");
                return Ok(());
            }
            Ok(o) => {
                log::warn!(
                    "systemd-run failed ({}); falling back to detached spawn",
                    String::from_utf8_lossy(&o.stderr).trim()
                );
            }
            Err(e) => log::warn!("systemd-run failed to run ({e}); falling back to detached spawn"),
        }
    }

    let log = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&log_path)
        .with_context(|| format!("打开日志文件 {}", log_path.display()))?;
    let log_err = log.try_clone().context("复制日志文件句柄")?;
    let mut cmd = Command::new(&exe);
    cmd.arg("daemon")
        .env("RUST_LOG", &rust_log)
        .stdin(Stdio::null())
        .stdout(Stdio::from(log))
        .stderr(Stdio::from(log_err));
    unsafe {
        cmd.pre_exec(|| {
            // Detach from the controlling terminal and process group.
            libc::setsid();
            Ok(())
        });
    }
    let child = cmd
        .spawn()
        .with_context(|| format!("启动 {}", exe.display()))?;
    log::debug!("spawned daemon pid {}", child.id());
    Ok(())
}

// ---------------------------------------------------------------------------
// doctor
// ---------------------------------------------------------------------------

fn tool_available(tool: &str) -> bool {
    Command::new("sh")
        .arg("-c")
        .arg(format!("command -v {tool} >/dev/null 2>&1"))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

fn doctor() -> Result<()> {
    let mut out = std::io::stdout();
    writeln!(out, "WayRecording {} 诊断", env!("CARGO_PKG_VERSION"))?;
    writeln!(out, "可执行文件: {}", config::current_exe().display())?;
    let cfg_path = config::config_path();
    writeln!(
        out,
        "配置文件: {}{}",
        cfg_path.display(),
        if cfg_path.exists() {
            ""
        } else {
            "（尚未创建；首次加载时写入默认配置）"
        }
    )?;
    writeln!(out, "数据目录: {}", config::data_dir().display())?;
    writeln!(out, "IPC socket: {}", config::ipc_socket_path().display())?;
    writeln!(
        out,
        "守护进程: {}",
        if ipc::is_running() {
            "运行中"
        } else {
            "未运行（wayrecording start 启动）"
        }
    )?;
    let token_dir = config::data_dir().join("screencast");
    let token_count = std::fs::read_dir(&token_dir)
        .map(|rd| {
            rd.filter_map(|e| e.ok())
                .filter(|e| e.path().extension().is_some_and(|x| x == "token"))
                .count()
        })
        .unwrap_or(0);
    writeln!(
        out,
        "门户恢复令牌: {token_count} 个（{}）",
        token_dir.display()
    )?;
    writeln!(
        out,
        "开机自启: {}",
        if config::autostart_enabled() {
            format!("已开启（{}）", config::autostart_path().display())
        } else {
            "未开启（wayrecording autostart on）".to_string()
        }
    )?;
    for key in [
        "XDG_SESSION_TYPE",
        "XDG_CURRENT_DESKTOP",
        "XDG_SESSION_DESKTOP",
        "WAYLAND_DISPLAY",
        "XDG_RUNTIME_DIR",
        "DBUS_SESSION_BUS_ADDRESS",
    ] {
        writeln!(
            out,
            "{key} = {}",
            std::env::var(key).unwrap_or_else(|_| "(未设置)".into())
        )?;
    }

    writeln!(out, "--- 外部工具 ---")?;
    for (tool, why) in [
        ("ffmpeg", "编码与音频合并（必需）"),
        ("pactl", "查询音频设备 / 应用（音频功能）"),
        ("parecord", "采集音频（pulseaudio-utils；音频功能）"),
        ("pw-dump", "校验分应用音频连接（可选）"),
        ("wpctl", "WirePlumber 控制（可选）"),
        ("systemd-run", "后台启动守护进程（可选，优先使用）"),
        ("notify-send", "测试桌面通知（可选）"),
    ] {
        writeln!(
            out,
            "工具 {tool}: {}（{why}）",
            if tool_available(tool) {
                "可用"
            } else {
                "缺失"
            }
        )?;
    }
    writeln!(out, "录屏 ffmpeg: {}", record::ffmpeg_report())?;

    writeln!(out, "--- 音频环境（pactl） ---")?;
    let snap = audio::gather_snapshot();
    if !snap.pactl_ok {
        writeln!(
            out,
            "音频: 无法查询（pactl 不可用，或 PipeWire/PulseAudio 未运行）"
        )?;
    } else {
        writeln!(
            out,
            "默认输出 sink: {}",
            if snap.default_sink.is_empty() {
                "（无）"
            } else {
                &snap.default_sink
            }
        )?;
        writeln!(
            out,
            "默认输入 source: {}",
            if snap.default_source.is_empty() {
                "（无）"
            } else {
                &snap.default_source
            }
        )?;
        let list = |v: Vec<String>| {
            if v.is_empty() {
                "（无）".to_string()
            } else {
                v.join("；")
            }
        };
        writeln!(
            out,
            "输出设备: {}",
            list(snap.sinks.iter().map(|d| d.display()).collect())
        )?;
        let mics: Vec<String> = snap
            .mic_sources()
            .into_iter()
            .map(|d| d.display())
            .collect();
        if mics.is_empty() {
            writeln!(
                out,
                "麦克风输入: （无真实输入设备；默认输入可能是系统声音回环，mic/both 模式会明确报错）"
            )?;
        } else {
            writeln!(out, "麦克风输入: {}", list(mics))?;
        }
        writeln!(
            out,
            "正在播放的应用: {}",
            list(
                audio::app_choices(&snap)
                    .into_iter()
                    .map(|(_, label)| label)
                    .collect()
            )
        )?;
    }

    writeln!(out, "--- 配置 ---")?;
    let cfg = Config::load();
    let ao = AudioOptions::from_config(&cfg);
    writeln!(
        out,
        "格式={} 帧率={} 鼠标指针={} 保存目录={} 模板={}",
        cfg.format,
        cfg.fps,
        if cfg.cursor { "嵌入" } else { "不嵌入" },
        cfg.output_dir,
        cfg.filename_template
    )?;
    writeln!(
        out,
        "音频={}（audio_mode={}，system_audio_device={}，mic_device={}，audio_app={}）",
        ao.summary(),
        cfg.audio_mode,
        if cfg.system_audio_device.is_empty() {
            "默认输出"
        } else {
            &cfg.system_audio_device
        },
        if cfg.mic_device.is_empty() {
            "默认输入"
        } else {
            &cfg.mic_device
        },
        if cfg.audio_app.is_empty() {
            "全部系统声音"
        } else {
            &cfg.audio_app
        }
    )?;
    writeln!(
        out,
        "延迟={} 秒 快捷键={} 通知={}",
        cfg.delay_secs,
        cfg.hotkey_record,
        if cfg.notifications { "开启" } else { "关闭" }
    )?;
    let out_dir = cfg.output_dir_path();
    writeln!(
        out,
        "输出目录: {}（{}）",
        out_dir.display(),
        if out_dir.is_dir() {
            "已存在"
        } else if out_dir.exists() {
            "存在但不是目录"
        } else {
            "尚不存在，录制时自动创建"
        }
    )?;

    if ao.active() {
        match audio::preflight(&ao) {
            Ok(tracks) => {
                let items: Vec<String> = tracks
                    .iter()
                    .map(|t| format!("{}（{}）", t.label, t.detail))
                    .collect();
                writeln!(out, "音频预检: 通过 → {}", items.join(" + "))?;
            }
            Err(e) => {
                writeln!(out, "音频预检: 当前配置不可用 → {e:#}")?;
            }
        }
    } else {
        writeln!(out, "音频预检: 未启用音频（audio_mode=off）")?;
    }

    if let Ok(o) = Command::new("systemctl")
        .args(["--user", "is-active", "app-wayrecording.service"])
        .output()
    {
        let state = String::from_utf8_lossy(&o.stdout).trim().to_string();
        writeln!(
            out,
            "systemd 用户单元 app-wayrecording.service: {}",
            if state.is_empty() { "未知" } else { &state }
        )?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn output_extension_matches_format() {
        assert_eq!(
            ensure_output_ext(PathBuf::from("/tmp/rec"), RecordFormat::WebM),
            PathBuf::from("/tmp/rec.webm")
        );
        assert_eq!(
            ensure_output_ext(PathBuf::from("/tmp/rec.mp4"), RecordFormat::Mp4),
            PathBuf::from("/tmp/rec.mp4")
        );
        assert_eq!(
            ensure_output_ext(PathBuf::from("/tmp/rec.MP4"), RecordFormat::Mp4),
            PathBuf::from("/tmp/rec.MP4")
        );
        assert_eq!(
            ensure_output_ext(PathBuf::from("/tmp/rec.mp4"), RecordFormat::Gif),
            PathBuf::from("/tmp/rec.gif")
        );
    }

    #[test]
    fn daemon_result_formatting() {
        assert_eq!(format_result(Ok("hi".into())), "OK hi");
        assert_eq!(format_result(Err("bad".into())), "ERR bad");
    }

    #[test]
    fn record_args_parse_cli_flags() {
        let cli = Cli::try_parse_from([
            "wayrecording",
            "record",
            "-o",
            "/tmp/a.webm",
            "--format",
            "webm",
            "--fps",
            "60",
            "--duration",
            "2.5",
            "--region",
            "10,20,640,480",
            "--no-cursor",
            "--audio",
            "both",
            "--system-device",
            "sink-a",
            "--mic-device",
            "mic-a",
            "--audio-app",
            "Firefox",
            "--delay",
            "5",
        ])
        .unwrap();
        let Commands::Record(a) = cli.command else {
            panic!("expected record");
        };
        assert_eq!(a.output.as_deref(), Some("/tmp/a.webm"));
        assert_eq!(a.format.as_deref(), Some("webm"));
        assert_eq!(a.fps, Some(60));
        assert_eq!(a.duration, Some(2.5));
        assert_eq!(a.region.as_deref(), Some("10,20,640,480"));
        assert!(a.no_cursor);
        assert_eq!(a.audio.as_deref(), Some("both"));
        assert_eq!(a.system_device.as_deref(), Some("sink-a"));
        assert_eq!(a.mic_device.as_deref(), Some("mic-a"));
        assert_eq!(a.audio_app.as_deref(), Some("Firefox"));
        assert_eq!(a.delay, Some(5));
        assert!(!a.stop);
    }

    #[test]
    fn all_subcommands_parse() {
        for argv in [
            vec!["wayrecording", "settings"],
            vec!["wayrecording", "daemon"],
            vec!["wayrecording", "start"],
            vec!["wayrecording", "stop"],
            vec!["wayrecording", "doctor"],
            vec!["wayrecording", "config"],
            vec!["wayrecording", "autostart", "on"],
            vec!["wayrecording", "record", "--stop"],
        ] {
            assert!(Cli::try_parse_from(&argv).is_ok(), "{argv:?}");
        }
        assert!(Cli::try_parse_from(["wayrecording"]).is_err());
    }
}
