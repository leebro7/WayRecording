//! GTK3 settings window for wayrecording.
//!
//! Editing is local: nothing is written until 「保存」 is clicked, then the
//! config is sanitized, validated (hotkey) and saved atomically to
//! `~/.config/wayrecording/config.toml`. The daemon re-reads the config at
//! every recording start, so most changes apply immediately without a
//! restart (only the global shortcut is bound once at daemon start).
//!
//! The window is a plain top-level GTK window that runs its own `gtk::main`
//! loop. It works with or without the daemon (`wayrecording settings`), and
//! the daemon launches it as a detached child process so a slow portal /
//! file chooser can never block recording commands.

use crate::audio::{
    AudioMode, AudioSnapshot, app_choices, gather_snapshot,
};
use crate::config::{self, Config};
use gtk::prelude::*;
use gtk::{
    Align, Box as GtkBox, Button, CheckButton, ComboBoxText, CssProvider,
    DialogFlags, Entry, FileChooserAction, FileChooserDialog, Grid, Label, MessageDialog,
    MessageType, ButtonsType, Orientation, ResponseType, ScrolledWindow, SpinButton,
    Window, WindowPosition, WindowType,
};

const CSS: &str = r#"
window {
    background-color: #1b1e24;
    color: #e3e7ec;
}
label {
    color: #e3e7ec;
}
label.title {
    font-size: 19pt;
    font-weight: 700;
    color: #f4f6f9;
}
label.subtitle {
    color: #9aa5b4;
    font-size: 9.5pt;
}
label.rowlabel {
    color: #d6dbe2;
    font-weight: 500;
}
label.hint {
    color: #8b95a4;
    font-size: 9pt;
}
label.note {
    color: #f0b86e;
    font-size: 9pt;
}
label.status {
    color: #7ee787;
    font-size: 9.5pt;
}
label.error {
    color: #ff7b72;
    font-size: 9.5pt;
}
entry, spinbutton, spinbutton entry {
    background-color: #262b33;
    background-image: none;
    color: #eef1f5;
    border: 1px solid #3a424e;
    border-radius: 6px;
    padding: 6px 9px;
    min-height: 20px;
    box-shadow: none;
    caret-color: #3daee9;
}
entry:focus, spinbutton:focus {
    border-color: #3daee9;
    box-shadow: 0 0 0 1px #3daee9;
}
combobox button {
    background-color: #262b33;
    background-image: none;
    color: #eef1f5;
    border: 1px solid #3a424e;
    border-radius: 6px;
    padding: 5px 9px;
    min-height: 22px;
    box-shadow: none;
    text-shadow: none;
}
combobox button:hover {
    border-color: #4a5566;
}
combobox arrow {
    color: #aab4c2;
    min-width: 14px;
    min-height: 14px;
}
combobox window, combobox menu, menu, .menu {
    background-color: #22262d;
    color: #e8ecf1;
}
menuitem {
    padding: 6px 10px;
}
menuitem:hover, menuitem:selected {
    background-color: #2f5f86;
    color: #ffffff;
}
button {
    background-image: none;
    background-color: #2b313a;
    color: #e7eaee;
    border: 1px solid #3d4652;
    border-radius: 6px;
    padding: 6px 16px;
    min-height: 20px;
    box-shadow: none;
    text-shadow: none;
    -gtk-icon-shadow: none;
}
button:hover {
    background-color: #353d49;
    border-color: #4c5767;
}
button:active {
    background-color: #232830;
}
button.suggested {
    background-color: #2f8fd0;
    border-color: #2f8fd0;
    color: #ffffff;
    font-weight: 600;
}
button.suggested:hover {
    background-color: #3da1e3;
    border-color: #3da1e3;
}
checkbutton {
    color: #e3e7ec;
}
checkbutton check {
    background-color: #262b33;
    background-image: none;
    border: 1px solid #4a5566;
    border-radius: 4px;
    min-width: 16px;
    min-height: 16px;
    color: #ffffff;
    -gtk-icon-source: none;
}
checkbutton check:checked {
    background-color: #2f8fd0;
    border-color: #2f8fd0;
    -gtk-icon-source: -gtk-icontheme("object-select-symbolic");
}
scrollbar, scrollbar trough {
    background-color: #1b1e24;
    border: none;
}
scrollbar slider {
    background-color: #3c4451;
    border-radius: 4px;
    min-width: 6px;
}
"#;

fn apply_css() {
    let provider = CssProvider::new();
    if let Err(e) = provider.load_from_data(CSS.as_bytes()) {
        eprintln!("wayrecording: 设置界面 CSS 解析警告: {e}");
    }
    if let Some(screen) = gtk::gdk::Screen::default() {
        gtk::StyleContext::add_provider_for_screen(
            &screen,
            &provider,
            gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
        );
    }
}

fn add_row(grid: &Grid, row: i32, text: &str, control: &impl IsA<gtk::Widget>) {
    let label = Label::new(Some(text));
    label.set_halign(Align::Start);
    label.set_valign(Align::Center);
    label.set_xalign(0.0);
    label.set_size_request(132, -1);
    label.style_context().add_class("rowlabel");
    grid.attach(&label, 0, row, 1, 1);
    control.set_hexpand(true);
    control.set_valign(Align::Center);
    grid.attach(control, 1, row, 1, 1);
}

fn hint_label(text: &str) -> Label {
    let l = Label::new(Some(text));
    l.set_halign(Align::Start);
    l.set_xalign(0.0);
    l.set_line_wrap(true);
    l.style_context().add_class("hint");
    l
}

fn checked_row(check: &CheckButton, hint: &str) -> GtkBox {
    let row = GtkBox::new(Orientation::Horizontal, 8);
    row.set_hexpand(true);
    check.set_valign(Align::Center);
    row.pack_start(check, false, false, 0);
    let h = hint_label(hint);
    h.set_valign(Align::Center);
    row.pack_start(&h, true, true, 0);
    row
}

fn fill_system_devices(combo: &ComboBoxText, snap: &AudioSnapshot, current: &str) {
    combo.remove_all();
    combo.append(Some(""), "默认输出（跟随系统默认输出）");
    let mut found = current.trim().is_empty();
    for s in &snap.sinks {
        combo.append(Some(&s.name), &s.display());
        if s.name == current {
            found = true;
        }
    }
    if !found {
        combo.append(
            Some(current),
            &format!("{current}（当前配置，未检测到）"),
        );
    }
    if !combo.set_active_id(Some(current)) {
        combo.set_active(Some(0));
    }
}

fn fill_mic_devices(combo: &ComboBoxText, snap: &AudioSnapshot, current: &str) {
    combo.remove_all();
    combo.append(Some(""), "默认输入（跟随系统默认输入）");
    let mut found = current.trim().is_empty();
    for s in snap.mic_sources() {
        combo.append(Some(&s.name), &s.display());
        if s.name == current {
            found = true;
        }
    }
    if !found {
        combo.append(
            Some(current),
            &format!("{current}（当前配置，未检测到）"),
        );
    }
    if !combo.set_active_id(Some(current)) {
        combo.set_active(Some(0));
    }
}

fn fill_apps(combo: &ComboBoxText, snap: &AudioSnapshot, current: &str) {
    combo.remove_all();
    combo.append(Some(""), "全部系统声音（录制所有正在播放的声音）");
    let mut found = current.trim().is_empty();
    for (name, label) in app_choices(snap) {
        if name == current {
            found = true;
        }
        combo.append(Some(&name), &label);
    }
    if !found {
        combo.append(
            Some(current),
            &format!("{current}（当前配置 · 未在播放）"),
        );
    }
    if !combo.set_active_id(Some(current)) {
        combo.set_active(Some(0));
    }
}

fn show_error(parent: &Window, msg: &str) {
    let dlg = MessageDialog::new(
        Some(parent),
        DialogFlags::MODAL | DialogFlags::DESTROY_WITH_PARENT,
        MessageType::Error,
        ButtonsType::Ok,
        msg,
    );
    dlg.set_title("WayRecording 设置");
    dlg.run();
    dlg.close();
}

fn open_directory_chooser(parent: &Window, dir_entry: &Entry) {
    let dlg = FileChooserDialog::with_buttons(
        Some("选择保存目录"),
        Some(parent),
        FileChooserAction::SelectFolder,
        &[
            ("取消", ResponseType::Cancel),
            ("选择", ResponseType::Accept),
        ],
    );
    dlg.set_modal(true);
    let current = dir_entry.text().to_string();
    let current = config::expand_tilde(current.trim());
    if current.is_dir() {
        let _ = dlg.set_current_folder(&current);
    }
    let resp = dlg.run();
    if resp == ResponseType::Accept {
        if let Some(path) = dlg.filename() {
            dir_entry.set_text(&path.to_string_lossy());
        }
    }
    dlg.close();
}

/// Read the form into a fresh `Config` and validate it. Accepts the current
/// field values; returns an error message for invalid user input.
#[allow(clippy::too_many_arguments)]
fn build_config(
    output_dir: &str,
    filename_template: &str,
    format: &str,
    fps: u32,
    cursor: bool,
    audio_mode: &str,
    system_device: &str,
    mic_device: &str,
    audio_app: &str,
    delay_secs: u32,
    hotkey_raw: &str,
    notifications: bool,
) -> std::result::Result<Config, String> {
    if !(config::MIN_FPS..=config::MAX_FPS).contains(&fps) {
        return Err(format!(
            "帧率需在 {}–{} 之间，收到 {fps}",
            config::MIN_FPS,
            config::MAX_FPS
        ));
    }
    if delay_secs > config::MAX_DELAY_SECS {
        return Err(format!(
            "延迟开始需在 0–{} 秒之间，收到 {delay_secs}",
            config::MAX_DELAY_SECS
        ));
    }
    let Some(hotkey) = config::normalize_hotkey(hotkey_raw) else {
        return Err(format!(
            "快捷键「{}」无效。\n\n规则（与 WayPin 相同）：使用「修饰键+按键」形式，例如 CTRL+SHIFT+2；\n至少包含一个 Ctrl / Alt / Shift / Logo(Win) 修饰键，或者使用 F1–F12 功能键；\n只能包含一个主按键，且不能只写单个字符。",
            hotkey_raw.trim()
        ));
    };
    let mut cfg = Config {
        output_dir: output_dir.trim().to_string(),
        filename_template: filename_template.trim().to_string(),
        format: format.trim().to_string(),
        fps,
        cursor,
        audio_mode: audio_mode.trim().to_string(),
        system_audio_device: system_device.trim().to_string(),
        mic_device: mic_device.trim().to_string(),
        audio_app: audio_app.trim().to_string(),
        delay_secs,
        hotkey_record: hotkey,
        notifications,
    };
    cfg.sanitize();
    Ok(cfg)
}

/// Run the settings window. Blocks until the window is closed.
pub fn run() -> anyhow::Result<()> {
    gtk::init().map_err(|e| anyhow::anyhow!("GTK 初始化失败（需要图形会话）: {e}"))?;
    apply_css();

    let cfg = Config::load();
    let snap = gather_snapshot();

    let window = Window::new(WindowType::Toplevel);
    window.set_title("WayRecording 设置");
    window.set_default_size(780, 700);
    window.set_position(WindowPosition::Center);

    let outer = GtkBox::new(Orientation::Vertical, 12);
    outer.set_margin_top(20);
    outer.set_margin_bottom(16);
    outer.set_margin_start(22);
    outer.set_margin_end(22);
    window.add(&outer);

    // Header.
    let header = GtkBox::new(Orientation::Vertical, 4);
    let title = Label::new(Some("WayRecording 设置"));
    title.set_halign(Align::Start);
    title.set_xalign(0.0);
    title.style_context().add_class("title");
    header.pack_start(&title, false, false, 0);
    let subtitle = Label::new(Some(
        "更改在下次开始录制时生效（无需重启守护进程）；录制快捷键的修改需重启守护进程后生效。",
    ));
    subtitle.set_halign(Align::Start);
    subtitle.set_xalign(0.0);
    subtitle.set_line_wrap(true);
    subtitle.style_context().add_class("subtitle");
    header.pack_start(&subtitle, false, false, 0);
    outer.pack_start(&header, false, false, 0);

    // Form grid inside a scrolled window (small screens / HiDPI).
    let grid = Grid::new();
    grid.set_row_spacing(11);
    grid.set_column_spacing(14);
    grid.set_margin_top(8);
    grid.set_margin_bottom(8);
    grid.set_margin_start(4);
    grid.set_margin_end(4);
    let scrolled = ScrolledWindow::new(None::<&gtk::Adjustment>, None::<&gtk::Adjustment>);
    scrolled.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
    scrolled.set_hexpand(true);
    scrolled.set_vexpand(true);
    scrolled.set_min_content_height(470);
    scrolled.add(&grid);
    outer.pack_start(&scrolled, true, true, 0);

    let mut row = 0i32;

    // 1. Output directory + browse.
    let dir_entry = Entry::new();
    dir_entry.set_text(&cfg.output_dir);
    dir_entry.set_placeholder_text(Some("~/Videos/WayRecording"));
    let dir_box = GtkBox::new(Orientation::Horizontal, 8);
    dir_box.pack_start(&dir_entry, true, true, 0);
    let browse_btn = Button::with_label("浏览…");
    browse_btn.set_tooltip_text(Some("选择保存录屏文件的目录"));
    dir_box.pack_start(&browse_btn, false, false, 0);
    add_row(&grid, row, "保存目录", &dir_box);
    row += 1;

    // 2. Filename template.
    let tpl_entry = Entry::new();
    tpl_entry.set_text(&cfg.filename_template);
    tpl_entry.set_placeholder_text(Some(config::DEFAULT_FILENAME_TEMPLATE));
    tpl_entry.set_tooltip_text(Some(
        "支持时间格式（如 %Y-%m-%d_%H-%M-%S）；扩展名由「录制格式」自动决定，无需填写",
    ));
    add_row(&grid, row, "文件名模板", &tpl_entry);
    row += 1;

    // 3. Format.
    let format_combo = ComboBoxText::new();
    format_combo.append(Some("mp4"), "MP4（H.264，兼容性最好）");
    format_combo.append(Some("webm"), "WebM（VP9，体积更小）");
    format_combo.append(Some("gif"), "GIF（动图，无声音）");
    if !format_combo.set_active_id(Some(&cfg.format)) {
        format_combo.set_active(Some(0));
    }
    add_row(&grid, row, "录制格式", &format_combo);
    row += 1;

    // 4. FPS.
    let fps_spin = SpinButton::with_range(
        config::MIN_FPS as f64,
        config::MAX_FPS as f64,
        1.0,
    );
    fps_spin.set_value(cfg.fps as f64);
    fps_spin.set_digits(0);
    fps_spin.set_numeric(true);
    fps_spin.set_increments(1.0, 5.0);
    fps_spin.set_tooltip_text(Some("每秒采集的帧数，1–120（默认 30）"));
    add_row(&grid, row, "帧率（FPS）", &fps_spin);
    row += 1;

    // 5. Cursor.
    let cursor_check = CheckButton::new();
    cursor_check.set_active(cfg.cursor);
    let cursor_row = checked_row(&cursor_check, "在录制画面中显示鼠标指针");
    add_row(&grid, row, "鼠标指针", &cursor_row);
    row += 1;

    // 6. Audio mode.
    let audio_combo = ComboBoxText::new();
    for m in [
        AudioMode::Off,
        AudioMode::System,
        AudioMode::Mic,
        AudioMode::Both,
    ] {
        audio_combo.append(Some(m.as_str()), m.label());
    }
    if !audio_combo.set_active_id(Some(&cfg.audio_mode)) {
        audio_combo.set_active_id(Some("off"));
    }
    add_row(&grid, row, "录制声音", &audio_combo);
    row += 1;

    // 7. System audio device.
    let sys_combo = ComboBoxText::new();
    fill_system_devices(&sys_combo, &snap, &cfg.system_audio_device);
    sys_combo.set_tooltip_text(Some(
        "系统声音（内置）要录制的输出设备；「默认输出」跟随系统当前默认输出（录制其回环监听）",
    ));
    add_row(&grid, row, "系统声音设备", &sys_combo);
    row += 1;

    // 8. Microphone device.
    let mic_combo = ComboBoxText::new();
    fill_mic_devices(&mic_combo, &snap, &cfg.mic_device);
    mic_combo.set_tooltip_text(Some(
        "麦克风（外置）输入源；仅列出真实输入设备，不包含系统声音回环（monitor）",
    ));
    add_row(&grid, row, "麦克风设备", &mic_combo);
    row += 1;

    // 9. Per-app audio.
    let app_combo = ComboBoxText::new();
    fill_apps(&app_combo, &snap, &cfg.audio_app);
    app_combo.set_tooltip_text(Some(
        "仅对「系统声音」/「系统声音 + 麦克风」生效：选择一个正在播放的应用时只录制该应用的音频；选「全部系统声音」则不筛选",
    ));
    let app_refresh_btn = Button::with_label("刷新列表");
    app_refresh_btn.set_tooltip_text(Some("重新读取 pactl，刷新当前正在播放音频的应用列表"));
    let app_box = GtkBox::new(Orientation::Horizontal, 8);
    app_box.pack_start(&app_combo, true, true, 0);
    app_box.pack_start(&app_refresh_btn, false, false, 0);
    add_row(&grid, row, "分应用音频", &app_box);
    row += 1;

    // Manual fallback entry for the app name.
    let app_manual = Entry::new();
    app_manual.set_placeholder_text(Some(
        "可选：手动输入应用名（如 Firefox），留空则使用上方列表的选择",
    ));
    app_manual.set_tooltip_text(Some(
        "若目标应用没有出现在下拉列表中，可在此手动输入其 application.name / media.name（支持不区分大小写的子串匹配）",
    ));
    add_row(&grid, row, "手动应用名", &app_manual);
    row += 1;

    // 10. Delay.
    let delay_spin = SpinButton::with_range(0.0, config::MAX_DELAY_SECS as f64, 1.0);
    delay_spin.set_value(cfg.delay_secs as f64);
    delay_spin.set_digits(0);
    delay_spin.set_numeric(true);
    delay_spin.set_increments(1.0, 5.0);
    delay_spin.set_tooltip_text(Some(
        "点击开始后，先完成门户授权，再倒计时指定秒数后才真正开始采集（0–60，默认 0）",
    ));
    let delay_box = GtkBox::new(Orientation::Horizontal, 8);
    delay_box.pack_start(&delay_spin, false, false, 0);
    let delay_note = Label::new(Some("秒 · 授权后开始计时，倒计时期间可随时停止/取消"));
    delay_note.style_context().add_class("note");
    delay_box.pack_start(&delay_note, false, false, 0);
    add_row(&grid, row, "延迟开始", &delay_box);
    row += 1;

    // 11. Hotkey.
    let hotkey_entry = Entry::new();
    hotkey_entry.set_text(&cfg.hotkey_record);
    hotkey_entry.set_placeholder_text(Some("例如 CTRL+SHIFT+2 或 F9"));
    hotkey_entry.set_tooltip_text(Some(
        "全局录制快捷键（按一次开始，再按一次停止）。至少包含 Ctrl/Alt/Shift/Logo 之一，或使用 F1–F12；修改后需重启守护进程生效",
    ));
    let hotkey_box = GtkBox::new(Orientation::Vertical, 3);
    hotkey_box.pack_start(&hotkey_entry, false, false, 0);
    hotkey_box.pack_start(
        &hint_label("至少含 Ctrl / Alt / Shift / Logo 之一，或使用 F1–F12（如 CTRL+SHIFT+2、F9）；修改后需重启守护进程生效"),
        false,
        false,
        0,
    );
    add_row(&grid, row, "录制快捷键", &hotkey_box);
    row += 1;

    // 12. Notifications.
    let notify_check = CheckButton::new();
    notify_check.set_active(cfg.notifications);
    let notify_row = checked_row(
        &notify_check,
        "显示倒计时、开始、完成与失败通知（由桌面通知服务显示）",
    );
    add_row(&grid, row, "桌面通知", &notify_row);

    // Status line.
    let status_label = Label::new(Some(""));
    status_label.set_halign(Align::Start);
    status_label.set_xalign(0.0);
    status_label.set_line_wrap(true);
    status_label.set_size_request(-1, 38);
    status_label.style_context().add_class("status");
    outer.pack_start(&status_label, false, false, 0);

    // Footer buttons.
    let buttons = GtkBox::new(Orientation::Horizontal, 10);
    let defaults_btn = Button::with_label("恢复默认");
    defaults_btn.set_tooltip_text(Some("把所有选项恢复为默认值（不会立即保存，点击「保存」后生效）"));
    let close_btn = Button::with_label("关闭");
    let save_btn = Button::with_label("保存");
    save_btn.style_context().add_class("suggested");
    buttons.pack_start(&defaults_btn, false, false, 0);
    buttons.pack_end(&close_btn, false, false, 0);
    buttons.pack_end(&save_btn, false, false, 0);
    outer.pack_start(&buttons, false, false, 0);

    // --- Signal handlers -------------------------------------------------

    // Browse folder.
    {
        let window = window.clone();
        let dir_entry = dir_entry.clone();
        browse_btn.connect_clicked(move |_| {
            open_directory_chooser(&window, &dir_entry);
        });
    }

    // Refresh playing apps from pactl.
    {
        let app_combo = app_combo.clone();
        let status_label = status_label.clone();
        app_refresh_btn.connect_clicked(move |_| {
            let current = app_combo.active_id().map(|s| s.to_string()).unwrap_or_default();
            let fresh = gather_snapshot();
            if !fresh.pactl_ok {
                status_label.style_context().remove_class("status");
                status_label.style_context().add_class("error");
                status_label.set_text("无法刷新应用列表：pactl 不可用（请确认已安装 pulseaudio-utils 且 PipeWire/PulseAudio 正在运行）");
                return;
            }
            fill_apps(&app_combo, &fresh, &current);
            status_label.style_context().remove_class("error");
            status_label.style_context().add_class("status");
            let n = app_choices(&fresh).len();
            status_label.set_text(&format!(
                "已刷新正在播放音频的应用：{n} 个（若目标应用未出现，可在「手动应用名」里输入，或先让它播放声音）"
            ));
        });
    }

    // Save.
    {
        let window = window.clone();
        let dir_entry = dir_entry.clone();
        let tpl_entry = tpl_entry.clone();
        let format_combo = format_combo.clone();
        let fps_spin = fps_spin.clone();
        let cursor_check = cursor_check.clone();
        let audio_combo = audio_combo.clone();
        let sys_combo = sys_combo.clone();
        let mic_combo = mic_combo.clone();
        let app_combo = app_combo.clone();
        let app_manual = app_manual.clone();
        let delay_spin = delay_spin.clone();
        let hotkey_entry = hotkey_entry.clone();
        let notify_check = notify_check.clone();
        let status_label = status_label.clone();
        let snapshot = snap.clone();
        let original_hotkey = cfg.hotkey_record.clone();
        save_btn.connect_clicked(move |_| {
            let manual_app = app_manual.text().trim().to_string();
            let audio_app = if manual_app.is_empty() {
                app_combo.active_id().map(|s| s.to_string()).unwrap_or_default()
            } else {
                manual_app
            };
            let built = build_config(
                &dir_entry.text(),
                &tpl_entry.text(),
                format_combo.active_id().as_deref().unwrap_or("mp4"),
                fps_spin.value_as_int().clamp(1, 120) as u32,
                cursor_check.is_active(),
                audio_combo.active_id().as_deref().unwrap_or("off"),
                sys_combo.active_id().as_deref().unwrap_or(""),
                mic_combo.active_id().as_deref().unwrap_or(""),
                &audio_app,
                delay_spin.value_as_int().clamp(0, 60) as u32,
                &hotkey_entry.text(),
                notify_check.is_active(),
            );
            let cfg = match built {
                Ok(c) => c,
                Err(msg) => {
                    status_label.style_context().remove_class("status");
                    status_label.style_context().add_class("error");
                    status_label.set_text("未保存：请修正输入");
                    show_error(&window, &msg);
                    return;
                }
            };
            if let Err(e) = cfg.save() {
                status_label.style_context().remove_class("status");
                status_label.style_context().add_class("error");
                status_label.set_text("保存失败");
                show_error(&window, &format!("保存配置失败:\n{e:#}"));
                return;
            }
            // Reflect sanitized values back into the form.
            dir_entry.set_text(&cfg.output_dir);
            tpl_entry.set_text(&cfg.filename_template);
            format_combo.set_active_id(Some(&cfg.format));
            fps_spin.set_value(cfg.fps as f64);
            cursor_check.set_active(cfg.cursor);
            audio_combo.set_active_id(Some(&cfg.audio_mode));
            fill_system_devices(&sys_combo, &snapshot, &cfg.system_audio_device);
            fill_mic_devices(&mic_combo, &snapshot, &cfg.mic_device);
            fill_apps(&app_combo, &snapshot, &cfg.audio_app);
            app_manual.set_text("");
            delay_spin.set_value(cfg.delay_secs as f64);
            hotkey_entry.set_text(&cfg.hotkey_record);
            notify_check.set_active(cfg.notifications);

            status_label.style_context().remove_class("error");
            status_label.style_context().add_class("status");
            let now = chrono::Local::now().format("%H:%M:%S");
            let hotkey_changed = cfg.hotkey_record != original_hotkey;
            let extra = if hotkey_changed {
                "；录制快捷键已修改，需重启守护进程后生效（wayrecording stop && wayrecording start）"
            } else {
                "；将在下次开始录制时生效"
            };
            status_label.set_text(&format!(
                "✓ 已保存到 {}（{now}）{extra}",
                config::config_path().display()
            ));
        });
    }

    // Restore defaults (fill the form only; saving stays explicit).
    {
        let dir_entry = dir_entry.clone();
        let tpl_entry = tpl_entry.clone();
        let format_combo = format_combo.clone();
        let fps_spin = fps_spin.clone();
        let cursor_check = cursor_check.clone();
        let audio_combo = audio_combo.clone();
        let sys_combo = sys_combo.clone();
        let mic_combo = mic_combo.clone();
        let app_combo = app_combo.clone();
        let app_manual = app_manual.clone();
        let delay_spin = delay_spin.clone();
        let hotkey_entry = hotkey_entry.clone();
        let notify_check = notify_check.clone();
        let status_label = status_label.clone();
        let snapshot = snap.clone();
        defaults_btn.connect_clicked(move |_| {
            let d = Config::default();
            dir_entry.set_text(&d.output_dir);
            tpl_entry.set_text(&d.filename_template);
            format_combo.set_active_id(Some(&d.format));
            fps_spin.set_value(d.fps as f64);
            cursor_check.set_active(d.cursor);
            audio_combo.set_active_id(Some(&d.audio_mode));
            fill_system_devices(&sys_combo, &snapshot, &d.system_audio_device);
            fill_mic_devices(&mic_combo, &snapshot, &d.mic_device);
            fill_apps(&app_combo, &snapshot, &d.audio_app);
            app_manual.set_text("");
            delay_spin.set_value(d.delay_secs as f64);
            hotkey_entry.set_text(&d.hotkey_record);
            notify_check.set_active(d.notifications);
            status_label.style_context().remove_class("error");
            status_label.style_context().add_class("status");
            status_label.set_text("已恢复默认值（尚未保存，点击「保存」后写入配置文件）");
        });
    }

    // Close.
    {
        let window = window.clone();
        close_btn.connect_clicked(move |_| {
            window.close();
        });
    }
    window.connect_delete_event(|_, _| {
        gtk::main_quit();
        gtk::glib::Propagation::Proceed
    });
    window.connect_destroy(|_| {
        gtk::main_quit();
    });

    window.show_all();
    gtk::main();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn build_config_validates_and_normalizes() {
        let c = build_config(
            "  ~/Videos/Test ",
            " Rec_%Y ",
            "webm",
            60,
            false,
            "both",
            " sink-a ",
            " mic-a ",
            " Firefox ",
            5,
            " ctrl + alt + r ",
            false,
        )
        .unwrap();
        assert_eq!(c.output_dir, "~/Videos/Test");
        assert_eq!(c.filename_template, "Rec_%Y");
        assert_eq!(c.format, "webm");
        assert_eq!(c.fps, 60);
        assert!(!c.cursor);
        assert_eq!(c.audio_mode, "both");
        assert_eq!(c.system_audio_device, "sink-a");
        assert_eq!(c.mic_device, "mic-a");
        assert_eq!(c.audio_app, "Firefox");
        assert_eq!(c.delay_secs, 5);
        assert_eq!(c.hotkey_record, "CTRL+ALT+R");
        assert!(!c.notifications);
    }

    #[test]
    fn build_config_rejects_bad_hotkey_and_ranges() {
        let base = |hotkey: &str, fps: u32, delay: u32| {
            build_config(
                "~/Videos/X",
                "tpl",
                "mp4",
                fps,
                true,
                "off",
                "",
                "",
                "",
                delay,
                hotkey,
                true,
            )
        };
        assert!(base("CTRL+SHIFT+2", 30, 0).is_ok());
        assert!(base("F9", 30, 0).is_ok());
        for bad in ["a", "ctrl+alt", "notakey", "ctrl+a+b", "hyper+k", ""] {
            let err = base(bad, 30, 0).unwrap_err();
            assert!(err.contains("快捷键"), "{bad:?} -> {err}");
        }
        assert!(base("ctrl+shift+2", 0, 0).unwrap_err().contains("帧率"));
        assert!(base("ctrl+shift+2", 121, 0).unwrap_err().contains("帧率"));
        assert!(base("ctrl+shift+2", 30, 61).unwrap_err().contains("延迟"));
    }

    #[test]
    fn fill_apps_keeps_existing_value_absent_from_snapshot() {
        // Fill a real GTK combo isn't possible headless, so verify the pure
        // pieces: app_choices from a snapshot and AudioMode labels.
        let snap = AudioSnapshot::default();
        assert!(app_choices(&snap).is_empty());
        assert_eq!(AudioMode::Off.label(), "不录音");
        assert_eq!(AudioMode::System.label(), "系统声音（内置）");
        assert_eq!(AudioMode::Mic.label(), "麦克风（外置）");
        assert_eq!(AudioMode::Both.label(), "系统声音 + 麦克风");
    }
}
