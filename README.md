# WayRecording

WayRecording 是一个独立的 Linux Wayland 录屏工具（Rust，0.1.0）：通过 XDG Desktop Portal `ScreenCast` 完成授权、用 PipeWire 采集画面、交给 ffmpeg 编码为 **MP4 / WebM / GIF**，可选录制**系统声音 / 麦克风 / 分应用音频**，支持**延迟开始**、**托盘图标**、**全局快捷键**、**GTK3 设置界面**与**后台守护进程**。

录屏核心（Portal 会话、PipeWire 采集、固定帧率时间线、编码）改写自 WayPin v0.2.0 的 `record.rs`，并按录屏场景做了扩展（区域裁剪、延迟、取消语义、音频混流对齐等）。配置、数据、socket 全部位于 `wayrecording` 自己的目录下，**与 WayPin 完全独立**，不读写 `~/.config/waypin`、`~/.local/share/waypin` 或 WayPin 的 IPC。

> 实现规模：`src/` 约 7200 行 Rust（`record.rs` 2249、`audio.rs` 1841、`main.rs` 1014、`settings_ui.rs` 856、`config.rs` 645、其余 4 个模块），单元测试 51 个全部通过。

---

## 功能一览

| 类别 | 能力 |
| --- | --- |
| 录制格式 | MP4（libx264 + yuv420p + `+faststart`，音频 AAC 192k）、WebM（libvpx-vp9，音频 Opus 160k，失败回退 libvorbis）、GIF（调色板过滤，忽略音频） |
| 画面 | 整工作区或 `--region X,Y,W,H`（逻辑工作区坐标）裁剪；可嵌入或隐藏鼠标指针（`--no-cursor` / 取消勾选）；奇数宽高自动补齐为偶数 |
| 音频 | `off` / `system`（系统声音回环）/ `mic`（麦克风输入）/ `both`；系统声音设备可选（默认输出或指定 sink）；麦克风设备可选（默认输入或指定 source）；`audio_app` 分应用只录某个正在播放的应用 |
| 延迟 | `--delay N`（0–60 秒）或配置 `delay_secs`；在**门户授权完成后**才开始倒计时；倒计时期间可用快捷键 / 托盘 / `--stop` / SIGINT 取消；CLI 每秒打印倒计时，守护进程用同一条桌面通知实时更新「录制将在 N 秒后开始」→「录制已开始」 |
| 停止 | 前台 `record`：Ctrl+C、`--duration`、`record --stop`（独立进程走 `record.pid`）；守护进程：托盘、快捷键、IPC、`wayrecording stop` |
| 界面 | GTK3 设置窗口（独立运行或由守护进程打开，不阻塞守护进程）；KDE 风格深色 CSS |
| 后台 | `daemon`（托盘 + GlobalShortcuts 快捷键监听 + Unix socket IPC，单实例）、`start`（优先 `systemd-run --user --unit=app-wayrecording`，否则分离进程）、`stop`（等录制收尾保存后退出） |
| 其它 | `doctor` 环境诊断、`config` 打印配置、`autostart on/off`、`--version` |

---

## 目录结构

```
wayrecording/
├── Cargo.toml / Cargo.lock
├── README.md
└── src/
    ├── main.rs          clap CLI、daemon 主循环、start/stop/doctor/autostart、IPC 客户端
    ├── record.rs        Portal ScreenCast + PipeWire 采集 + ffmpeg 编码 + 延迟/取消/单实例
    ├── audio.rs         pactl/parecord 音频计划与采集、pw-dump 连接校验、WAV 时长解析、ffmpeg 混流参数
    ├── config.rs        配置读写/清理/原子保存、路径、快捷键归一化、autostart
    ├── settings_ui.rs   GTK3 设置窗口
    ├── hotkeys.rs       GlobalShortcuts portal 会话与 Activated 监听
    ├── tray.rs          ksni 托盘
    ├── ipc.rs           Unix socket 单实例 IPC
    └── notify.rs        org.freedesktop.Notifications 桌面通知（可替换同一条通知）
```

---

## 构建依赖

Ubuntu / Debian 包名（已在 Ubuntu 26.04 环境验证）：

```bash
sudo apt install \
  build-essential pkg-config \
  libpipewire-0.3-dev libspa-0.2-dev clang libclang-dev \
  libgtk-3-dev \
  ffmpeg pulseaudio-utils
# 可选：pw-dump（libpipewire-0.3-bin）用于分应用音频连接校验；wpctl（wireplumber）仅供参考
```

运行时必需：`ffmpeg`（含 libx264 / libvpx / libopus 或 libvorbis）、`pactl`、`parecord`（`pulseaudio-utils`，PipeWire 的 pulse 兼容层即可）。`pw-dump`、`wpctl`、`systemd-run`、`notify-send` 为可选。运行 `wayrecording doctor` 可一次性检查所有工具与音频环境。

### 构建

Rust 1.97.1，edition 2024。

```bash
cd /home/leebro/WORKPLACE/Rust/wayrecording
cargo build --release
# 产物：target/release/wayrecording
```

> 本机测试时的特殊情况：`libpipewire` 开发文件是通过 `/tmp/opencode/pwdev` 的 pkg-config sysroot 提供的，因此每次 `cargo` 都带以下环境（**没有**写进 `.cargo/config.toml`）：
>
> ```bash
> export PKG_CONFIG_PATH=/tmp/opencode/pwdev/usr/lib/x86_64-linux-gnu/pkgconfig
> export PKG_CONFIG_SYSROOT_DIR=/tmp/opencode/pwdev
> export LIBCLANG_PATH=/usr/lib/x86_64-linux-gnu
> export BINDGEN_EXTRA_CLANG_ARGS="-I/usr/include -I/usr/include/x86_64-linux-gnu -I/usr/lib/gcc/x86_64-linux-gnu/15/include"
> ```
>
> 正常系统若已 `apt install libpipewire-0.3-dev libspa-0.2-dev libclang-dev`，直接 `cargo build --release` 即可。

### 安装（可选）

```bash
install -Dm755 target/release/wayrecording ~/.local/bin/wayrecording
# 桌面条目：xdg-desktop-portal 依靠 <app-id>.desktop 识别应用身份
# （GlobalShortcuts 需要合法 app id；WayPin 的 waypin.desktop 也是同样做法）
mkdir -p ~/.local/share/applications
cat > ~/.local/share/applications/wayrecording.desktop <<'EOF'
[Desktop Entry]
Type=Application
Name=WayRecording
Name[zh_CN]=WayRecording 录屏
Comment=Wayland-native screen recorder
Exec="/home/leebro/.local/bin/wayrecording" settings
Icon=media-record
Terminal=false
NoDisplay=true
Categories=AudioVideo;Recorder;
StartupNotify=false
EOF
# 开机自启（写入 ~/.config/autostart/wayrecording.desktop，Exec="<当前可执行文件>" daemon）
wayrecording autostart on
```

> 通过 `wayrecording start` 以 `systemd-run --user --unit=app-wayrecording` 启动时，`xdg-desktop-portal` 从单元名推导出 app id = `wayrecording`，于是 ScreenCast 恢复令牌存为 `~/.local/share/wayrecording/screencast/wayrecording.token`，GlobalShortcuts 组件名为 `wayrecording`。如果没有 `~/.local/share/applications/wayrecording.desktop`，GlobalShortcuts 的 `CreateSession` 会被门户拒绝（`An app id is required`），守护进程会记录 warning 并继续提供托盘 / IPC 功能，不影响录屏。桌面条目存在时首次绑定快捷键，KDE 会弹出「已请求全局快捷方式」确认框（见「运行行为说明」）。

---

## 命令行用法

```
wayrecording <COMMAND>

  record      录制屏幕（前台运行，Ctrl+C 结束；--stop 可停止守护进程或独立录制）
  settings    打开 GTK3 设置界面（不依赖守护进程）
  daemon      前台运行守护进程（托盘 + 全局快捷键 + IPC）
  start       在后台启动守护进程（优先 systemd-run --user，失败则分离进程）
  stop        停止后台守护进程（若正在录制会先停止并保存录制）
  doctor      诊断运行环境（ffmpeg 编码器、音频设备、应用、配置、工具）
  config      打印当前配置（TOML）
  autostart   开机自启：on / off
  --version / --help
```

### `record`

| 选项 | 说明 |
| --- | --- |
| `-o, --output <PATH>` | 输出文件路径；省略则按配置的 `output_dir` + `filename_template` 生成。支持 `~` 展开。显式扩展名 `.mp4/.webm/.gif` 会决定格式（若与 `--format`/配置不同会打印提示并纠正扩展名；其它扩展名按 `--format`/配置补全） |
| `--format <mp4\|webm\|gif>` | 容器格式；优先级：显式 `--format` > `-o` 扩展名 > 配置 |
| `--fps <1–120>` | 帧率；越界直接报错（不静默 clamp） |
| `--duration <SECONDS>` | 录制时长（秒）；省略则录到 Ctrl+C / `--stop` / 再次触发快捷键 |
| `--region <X,Y,W,H>` | 裁剪区域（逻辑工作区坐标，相对整张工作区截图左上角）；必须 4 个整数且 W、H > 0，越界报错 |
| `--no-cursor` | 不嵌入鼠标指针（覆盖配置的 `cursor=true`） |
| `--audio <off\|system\|mic\|both>` | 音频模式；省略用配置 |
| `--system-device <NAME>` | 系统声音输出设备（sink 名或 monitor 源名）；空 = 默认输出 |
| `--mic-device <NAME>` | 麦克风输入 source 名；空 = 默认输入 |
| `--audio-app <APP>` | 分应用音频筛选（`application.name` / `media.name` 等，不区分大小写子串）；空 = 全部系统声音。仅对 `system`/`both` 生效 |
| `--delay <0–60>` | 延迟开始秒数；越界报错 |
| `--stop` | 停止正在进行的录制：有守护进程录制时通过 IPC 发 `record-stop`；发现独立 `record` 进程（读 `$XDG_RUNTIME_DIR/wayrecording/record.pid` 并校验 `/proc/<pid>/comm` 以 `wayrecording` 开头）则发 SIGTERM。两种都试，命令总是返回 0 |

示例：

```bash
# 默认配置：MP4 30fps 整工作区，录到 Ctrl+C
wayrecording record

# 5 秒 WebM，只录系统声音里的 Spotify
wayrecording record --format webm --duration 5 --audio system --audio-app Spotify

# 延迟 3 秒 + 区域裁剪 + 无指针的 GIF（GIF 忽略音频）
wayrecording record --format gif --region 100,100,640,360 --no-cursor --delay 3 -o demo.gif

# 停止守护进程正在进行的录制（或独立 record 进程）
wayrecording record --stop
```

`record` 前台运行期间：延迟倒计时每秒打印 `录制将在 N 秒后开始…`；取消（倒计时期间 `--stop`/SIGINT，或等待门户 Start 期间 SIGINT）打印 `已取消录制` 并以 0 退出；编码/ffmpeg 失败则以非 0 退出并删除未完成的输出文件。独立录制进程把 PID 写入 `$XDG_RUNTIME_DIR/wayrecording/record.pid`。

### 守护进程：`start` / `stop` / `daemon`

```bash
wayrecording start    # 后台启动；已在运行则提示「守护进程已在运行」
wayrecording stop     # 发送 quit；若正在录制则先停止并等待保存完成，再退出
wayrecording daemon   # 前台运行（由 systemd-run / autostart 调用；日志走 journal 或 daemon.log）
```

- `start` 优先使用 `systemd-run --user --unit=app-wayrecording --collect --service-type=simple --description="WayRecording screen recorder daemon" --setenv=RUST_LOG=... <exe> daemon`，随后轮询 IPC `ping` 最多约 8 秒（160×50ms）确认就绪；`systemd-run` 不可用或失败时回退为分离子进程（`setsid`，日志写入 `$XDG_RUNTIME_DIR/wayrecording/daemon.log`）。日志通过 `journalctl --user -u app-wayrecording` 查看。
- `stop` 通过 IPC 发送 `quit`，并等待最多 3 秒让 socket 消失；守护进程收到 `quit` 后若正在采集会先停止采集、完成混流写文件（最多等 15 秒；若还在门户授权/延迟阶段最多等 3 秒即取消），然后退出并打印 `WayRecording 守护进程已停止（录制已停止，正在退出）`。未运行时打印 `WayRecording 守护进程未运行`（退出码 0）。
- 守护进程为单实例：IPC 绑定在 `$XDG_RUNTIME_DIR/wayrecording/ipc.sock`，重复启动会检测到已有实例并退出。

### IPC 协议

Unix socket `$XDG_RUNTIME_DIR/wayrecording/ipc.sock`，纯文本一行命令，一行回复（`OK ...` 或 `ERR ...`）：

| 命令 | 行为 |
| --- | --- |
| `ping` | 回复 `OK pong` |
| `record` | 切换录制：未录制时开始，已录制（含授权/延迟阶段）时停止。开始时会**重新读取** `~/.config/wayrecording/config.toml`（改格式/帧率/延迟/音频/保存目录无需重启守护进程）；回复 `OK 开始录制 → <路径>（格式，fps，音频：…，延迟 N 秒）` 或 `OK 已请求停止录制`；已有录制时 `ERR 已有录制正在进行（按录制快捷键或托盘「停止录制」结束当前录制）` |
| `record-stop` | 请求停止当前录制（等价于录制中再按一次快捷键）；未录制时也回复 `OK` |
| `settings` | 以分离进程（`setsid`，stdio 重定向）启动 `<当前可执行文件> settings`，回复 `OK 已打开设置窗口`；不阻塞守护进程主循环 |
| `quit` | 停止录制并等待收尾后让 daemon 主循环退出；回复 `OK 录制已停止，正在退出` |

IPC 读超时 25 秒（CLI 侧发 `quit` 等 20 秒）；托盘/快捷键的触发以 fire-and-forget 方式投递到同一主循环的命令队列。

### 托盘（ksni / StatusNotifierItem）

菜单项（动态刷新）：
- `开始录制` / `停止录制`：根据录制状态动态切换（授权/延迟/采集阶段均显示「停止录制」，触发 `record-stop`）
- 状态行（禁用项）：`○ 状态：空闲` / `● 状态：录制中（含倒计时/等待授权）`
- `设置…`（发 `settings`，启动设置窗口）
- `退出 WayRecording`（发 `quit`，与 IPC 一致：停止录制并等待保存后退出）

托盘图标随状态切换（空闲 `media-record`，录制中 `media-record-symbolic`，并内嵌 32px pixmap）。左键激活（`activate`）等同切换录制（空闲发 `record`，录制中发 `record-stop`）。托盘启动失败（如没有 StatusNotifierWatcher）只记录日志，不影响 IPC/快捷键。

### 全局快捷键（Portal GlobalShortcuts）

- 通过 `org.freedesktop.portal.GlobalShortcuts`（v2）注册**单个** shortcut：id `record`，description `录制屏幕（开始/停止）`，首选按键取自配置 `hotkey_record`（默认 `CTRL+SHIFT+2`，归一化为 `Ctrl+Shift+2` 传给门户）。
- 监听门户 `Activated` 信号触发 toggle（与 IPC `record` 等价）。
- 第一次绑定（或系统里没有该应用快捷方式记录时）KDE 会弹出「已请求全局快捷方式 — WayRecording 想要注册以下 1 个快捷方式：录制屏幕（开始/停止）」确认框，点击「确定」后绑定生效并记录日志 `bound shortcuts: ... trigger_description Ctrl+Shift+2` 与 `listening for global shortcut activations`。之后重启守护进程不再弹框（KGlobalAccel 记住组件 `wayrecording` 的快捷键）。
- 修改 `hotkey_record` 后需重启守护进程（`wayrecording stop && wayrecording start`）才会重新绑定。

---

## 配置文件

位置：`~/.config/wayrecording/config.toml`（独立于 WayPin）。首次运行任意命令若文件不存在会自动写入默认配置。读取时会做 `sanitize()`（空目录/模板回默认、格式大小写与未知值回 `mp4`、`fps` clamp 到 1–120、`audio_mode` 未知值回 `off`、`delay_secs` clamp 到 0–60、`hotkey_record` 按 `normalize_hotkey` 校验失败回 `CTRL+SHIFT+2`）；保存为**原子写入**（同目录临时文件 + `sync_all` + rename）；配置内容非法（TOML 解析失败）时记录 warning 并使用默认值。

| 字段 | 类型 | 默认值 | 说明 |
| --- | --- | --- | --- |
| `output_dir` | string | `"~/Videos/WayRecording"` | 保存目录（`~` 展开，不存在时录制前自动创建） |
| `filename_template` | string | `"WayRecording_%Y-%m-%d_%H-%M-%S"` | strftime 本地时间模板（不含扩展名）；扩展名由 `format` 自动决定。重名时自动追加 `_1`、`_2`… |
| `format` | string | `"mp4"` | `mp4` \| `webm` \| `gif` |
| `fps` | int | `30` | 1–120 |
| `cursor` | bool | `true` | 是否把鼠标指针嵌入视频 |
| `audio_mode` | string | `"off"` | `off` \| `system` \| `mic` \| `both` |
| `system_audio_device` | string | `""` | 空 = 跟随默认输出；可填 sink 名（自动取 `<sink>.monitor`）或 monitor 源名 |
| `mic_device` | string | `""` | 空 = 跟随默认输入；可填真实输入 source 名（monitor 源会被拒绝） |
| `audio_app` | string | `""` | 空 = 全部系统声音；否则只录制匹配的正在播放应用（`application.name` / `media.name` / 进程二进制名，不区分大小写子串） |
| `delay_secs` | int | `0` | 0–60；门户授权完成后才开始倒计时 |
| `hotkey_record` | string | `"CTRL+SHIFT+2"` | 全局快捷键；校验规则与 WayPin 的 `normalize_hotkey` 相同（见下） |
| `notifications` | bool | `true` | 倒计时/开始/完成/取消/失败桌面通知 |

`wayrecording config` 打印当前生效配置。

### 快捷键校验规则（与 WayPin 一致）

- 形式 `修饰键+按键`，例如 `CTRL+SHIFT+2`，大小写不敏感，保存时归一化为 `Ctrl+Shift+2` 风格；
- 至少包含一个 `Ctrl` / `Alt` / `Shift` / `Logo`(Win) 修饰键，**或者**主键为 `F1`–`F12`；
- 只能有一个主按键，不能只写单个字符（例如 `X` 无效）；
- 无效时设置界面弹出错误提示并拒绝保存，`config.toml` 中非法值读回时回退默认 `CTRL+SHIFT+2`。

---

## 设置界面（GTK3）

```bash
wayrecording settings     # 独立打开
# 或守护进程托盘「设置…」/ IPC `settings` / 桌面条目
```

控件（自上而下）：

| 界面项 | 控件 | 对应配置 |
| --- | --- | --- |
| 保存目录 | 文本框 + `浏览…`（FileChooser 选文件夹） | `output_dir` |
| 文件名模板 | 文本框（提示支持 strftime，扩展名自动） | `filename_template` |
| 录制格式 | 下拉：MP4（H.264，兼容性最好）/ WebM（VP9）/ GIF | `format` |
| 帧率（FPS） | 数字框 1–120 | `fps` |
| 鼠标指针 | 复选「在录制画面中显示鼠标指针」 | `cursor` |
| 录制声音 | 下拉：不录音 / 系统声音（内置）/ 麦克风（外置）/ 系统声音 + 麦克风 | `audio_mode` |
| 系统声音设备 | 下拉：`默认输出（跟随系统默认输出）` + `pactl` 列出的 sink（显示 `描述 — 名称`） | `system_audio_device` |
| 麦克风设备 | 下拉：`默认输入（跟随系统默认输入）` + `pactl` 中非 monitor 的输入 source | `mic_device` |
| 分应用音频 | 下拉：`全部系统声音` + 当前正在播放的应用（解析 `pactl list sink-inputs` 的 `application.name` / `media.name`）+ `刷新列表` 按钮；另有「手动应用名」文本框作为下拉里没有目标应用时的手动输入。若配置里已有的 `audio_app` 当前不在播放列表中，会保留该值并作为选项显示 | `audio_app` |
| 延迟开始 | 数字框 0–60，下方注释「授权后开始计时（先完成门户授权，再倒计时指定秒数后才真正开始采集）」 | `delay_secs` |
| 录制快捷键 | 文本框，保存时用 `normalize_hotkey` 校验，无效则弹出错误对话框并拒绝保存 | `hotkey_record` |
| 桌面通知 | 复选「显示倒计时、开始、完成与失败通知」 | `notifications` |

底部按钮：`恢复默认`（把所有控件重置为默认值，提示「已恢复默认值（尚未保存…）」，不立即写盘）、`保存`（校验 → `sanitize()` → 原子写入 → 底部显示 `✓ 已保存到 /home/leebro/.config/wayrecording/config.toml（HH:MM:SS）；将在下次开始录制时生效`；失败时显示错误信息）、`关闭`（关闭窗口）。

窗口标题「WayRecording 设置」，顶部提示「更改在下次开始录制时生效（无需重启守护进程）；录制快捷键的修改需重启守护进程后生效。」深色 KDE 风格 GTK CSS（固定深色调色板，不依赖系统主题）。`settings` 是独立进程：由守护进程 IPC 拉起时不阻塞 daemon（已实测设置窗口打开期间 `ping` 正常返回）。

---

## 实现说明

### 1. 录屏管线（`record.rs`）

1. 连接 `org.freedesktop.portal.Desktop` 的 `ScreenCast`，`CreateSession` → `SelectSources`（type=Monitor 工作区整体、多选关闭、恢复令牌 `restore_token` 取自 `~/.local/share/wayrecording/screencast/<app-id>.token`，按 `/proc/self/cgroup` 中 `app-<id>.service|scope` 推导 app id，普通进程回退 `default`）→ `Start`（parent_window 传空，KDE 显示工作区选择/授权对话框，或凭有效恢复令牌直接通过不弹框）。
2. 解析 `Streams` 得到 PipeWire remote fd、node id；`OpenPipeWireRemote` 接 PipeWire；流 `position` 缺失时按 `(0,0)` 处理，画面尺寸取 `size`。
3. 若 `delay_secs > 0`：**在门户 Start 授权完成之后**进入倒计时循环（每秒调用 reporter 的 `countdown`），期间检查取消标志。
4. 协商视频格式（BGRx 等 RGBA/BGRA/RGBx 类），按 `--region X,Y,W,H` 逻辑坐标裁剪；因 PipeWire 行 stride 可能大于宽度，按 stride 读取；奇数宽高补齐到偶数（yuv420p 要求）。
5. 固定帧率时间线：按 `frames = floor(elapsed * fps)` 填充时间线，源帧不足时**重复上一帧**，保证输出视频时长与真实时间一致；帧缓冲区经有界通道送入编码线程。
6. 编码：ffmpeg 子进程从 stdin 读取 rawvideo（`-f rawvideo -pix_fmt <协商格式> -s WxH -r fps -i -`）。MP4：`-c:v libx264 -preset veryfast -crf 20 -pix_fmt yuv420p -movflags +faststart`（无 libx264 时回退 `mpeg4 -q:v 4`）；WebM：`-c:v libvpx-vp9 -b:v 0 -crf 32 -deadline good -cpu-used 4 -row-mt 1 -pix_fmt yuv420p`（回退 `libvpx -b:v 2M -crf 30`）；GIF：`split` → `palettegen=max_colors=256:stats_mode=diff` → `paletteuse`，`-loop 0`。
7. 完成时停止 ffmpeg（关闭 stdin 等其写完尾部并正常退出），然后执行音频混流（见下）到最终输出；任一步失败都会终止子进程并删除半成品输出文件。结束后写日志 `recording saved: ... (WxH, fps, N frames, T s, K dropped, audio=[...])`。

**取消语义**：
- 等待门户 `Start` 响应期间（对话框还开着）：收到停止请求（快捷键/托盘/`--stop`/SIGINT）时通过 RAII `FlagGuard` 在约 2 秒内 `Close` 门户会话让对话框关闭，命令打印 `已取消录制` 并以 0 退出；不产生文件。实测 SIGINT 到退出 0.11 秒、对话框消失。
- 延迟倒计时期间：立即返回 `录制已取消`，打印 `已取消录制`，退出码 0，不留文件/临时目录。
- 采集/编码期间：走正常收尾（停止采集 → 写尾部 → 混流 → 保存），文件完整可播放。

**单实例**：`try_begin()` 原子互斥；守护进程侧 `spawn_daemon_recording` 在已有录制时立刻返回错误，IPC 回复 `ERR 已有录制正在进行…`。

### 2. 音频（`audio.rs`）

- 采集工具是 PulseAudio 兼容层的 `parecord`（PipeWire 提供 `pulseaudio-utils` 兼容），每个音轨一个独立 helper 子进程，输出 48 kHz / 立体声 / s16le WAV 到与输出文件同目录的私有临时目录 `.wayrecording-tmp-<pid>-<nonce>`（`TempDir`，结束/失败自动清理）。
- 音频计划（`plan_tracks`）在开始采集前确定并做**显式校验**（CLI 直接报错退出 1，守护进程在通知/回复中报错，不会悄悄录成静音）：
  - `system`：默认输出 sink（`pactl get-default-sink`）或 `system_audio_device`（sink 名自动加 `.monitor`）→ `parecord --device=<source>.monitor --client-name=wayrecording --stream-name=system ...`。
  - `mic`：`mic_device` 或默认输入 source（`pactl get-default-source`）；若解析到的是 `.monitor` 回环源且没有真实麦克风，直接报错（不把系统声音当麦克风）；设备不存在/是 monitor 也报错。
  - `audio_app`（仅 `system`/`both`）：解析 `pactl list sink-inputs`（`Sink Input #N`、`Sink:`、`Corked:`、`application.name`、`media.name`、`application.process.binary`），不区分大小写子串匹配；对每个匹配且未 cork 的 sink-input 启动 `parecord --monitor-stream=<index> --client-name=wayrecording --stream-name=app-<index>`；没有任何匹配时明确报错「未找到正在播放的应用 …」；即使应用稍后暂停/停止，helper 仍会运行（**已知限制**：录不到后续变化，见下）。
  - `both`：系统声音 + 麦克风各一路，混流时 `amix`。
- 分应用连接校验（`pw-dump` 可选增强）：启动 helper 后调用 `pw-dump`，在节点里找 `media.class=Stream/Input/Audio` 且 `media.name` 等于 `wayrecording-<stream-name>` 的采集节点，并校验它与目标 sink-input 节点（`object.serial == pulse index`）之间存在 link；重试 10 次 × 120ms 仍无法验证则明确报错并清理 helper。`pw-dump` 不存在或输出不可解析时记录 warning 并跳过校验（不阻塞录制）。实测 `--audio system --audio-app paplay` 通过校验并录到 440 Hz 测试音（mean −24.1 dB）。
- **WAV 时长**：`AudioFile { label, path, duration_secs }`，`duration_secs` 由 `wav_duration_secs()` 读取 RIFF `data` chunk 大小 ÷ 192000 字节/秒（48k×2ch×2B）得到，回退 `(文件长度-44)/192000`。
- **音视频对齐**（`mux_args` / `mux_audio`）：录制结束时取得视频时长 `V = frames / fps`。用 `-filter_complex` 对每条音轨：音频比视频长（`duration - V > 0.02`）则 `atrim=start=<delta>,asetpts=PTS-STARTPTS`；比视频短（`V - duration > 0.02`）则 `adelay=<ms>:all=1` 补静音对齐；然后统一 `apad=whole_dur=V,atrim=end=V,asetpts=PTS-STARTPTS` 精确裁/补到 `V`；多音轨再 `amix=inputs=N:duration=longest:normalize=0`。ffmpeg 以 `-map 0:v:0 -map [aout] -c:v copy` 复制视频流，音频编码按容器：MP4 `-c:a aac -b:a 192k`（+faststart），WebM `-c:a libopus -b:a 160k`，失败回退 `-c:a libvorbis`，GIF 忽略音频（记录日志提示）。**不使用 `-shortest`**（实测它会在音频较短时把视频尾部截掉几帧），保证视频帧数完整且音轨长度 = 视频时长。
- helper 收尾：停止采集时先 SIGTERM/SIGINT 并等待退出（超时再 kill），再读 WAV；清理临时目录。

### 3. 延迟与通知

- CLI：`record --delay N` 每秒打印 `录制将在 N 秒后开始…`，结束打印 `倒计时结束，开始采集…`。
- 守护进程：`DaemonReporter` 用 `notify_with(replaces_id, ...)` 始终替换同一条通知：倒计时 `录制将在 N 秒后开始；再次按录制快捷键或托盘「停止录制」可取消。`（每次 `replaces_id` 复用第一次返回的 id，`dbus-monitor` 实测 id 依次 104←104←104），开始 `录制已开始`，结束 `录制完成`（含保存路径、分辨率、fps、时长、帧数、音频轨），取消 `录制已取消`，失败 `录制失败` 并附错误原因。`notifications=false` 时完全不发通知。

### 4. 守护进程

- 主线程用 `std::sync::mpsc` 事件循环：`DaemonTx = Sender<(String, Sender<String>)>`，IPC 连接线程把 `(command, reply_tx)` 送入队列并同步等回复；托盘与快捷键把 fire-and-forget 命令投递到同一队列。
- `record`：每次（重新）`Config::load()` 读取配置 → 生成唯一输出路径（若同名已存在追加 `_1`、`_2`…）→ `record::spawn_daemon_recording(cfg, opts)` 新线程执行（RAII `ActiveGuard` 结束时 `RECORDING=false` 并刷新托盘）。
- `quit`：`stop_recording_and_wait`（采集阶段最多等 15 秒让 ffmpeg/混流写完；授权或延迟阶段最多等 3 秒）→ 跳出主循环 → 退出码 0。
- 隐藏细节：守护进程日志 `wayrecording 0.1.0 starting daemon (config: ...; hotkey=...)`、`tray icon registered`、`daemon ready`、`listening for global shortcut activations`。

---

## 测试与验证结果

> 以下均在本机（Ubuntu 26.04，KDE Plasma Wayland，PipeWire 1.x，ffmpeg 8.0.1，xdg-desktop-portal 1.21.1 + portal-kde 6.6.7，Rust 1.97.1）实测；GUI/门户/守护进程测试均注入了完整的 Wayland 会话环境变量（`WAYLAND_DISPLAY=wayland-0`、`DBUS_SESSION_BUS_ADDRESS=unix:path=/run/user/1000/bus`、`XDG_CURRENT_DESKTOP=KDE` 等）。

### 单元测试

```
cargo test
test result: ok. 51 passed; 0 failed; 0 ignored
```

覆盖：输出扩展名与路径归一化、`mux_args`（单/双音轨、trim/adelay/apad、无音频、MP4/WebM/GIF）、`wav_duration_secs` RIFF 解析、`plan_tracks`（off/system/mic/both、设备选择、monitor 拒绝、分应用匹配与大小写、无匹配报错）、`pactl` 输出解析、`Config` 默认值/sanitize/往返序列化/非法值回退、`normalize_hotkey`、autostart 内容、延迟与取消相关逻辑、clap 参数解析、守护进程回复格式、设置界面 `build_config` 校验。

### 端到端录制（ffprobe 实测）

| 场景 | 命令/配置 | 结果 |
| --- | --- | --- |
| MP4 | `record --duration 2 --fps 30 -o t2.mp4` | h264 yuv420p 4600×1920，30 fps，60 帧，2.000 s；moov 在偏移 36（mdat 之前）→ faststart 生效 |
| WebM | `record --format webm --fps 10 --duration 1` | vp9 4600×1920，10 fps，10 帧，1.000 s |
| GIF + 区域 + 音频忽略 | `record --format gif --fps 15 --duration 1 --region 100,100,640,360 --audio system` | gif 640×360，15 fps，15 帧，1.000 s，rc=0，日志提示 GIF 忽略音频 |
| 延迟 | `record --delay 3 --duration 1 --fps 10` | 打印 `录制将在 3/2/1 秒后开始…` → `倒计时结束，开始采集…`，文件 10 帧 1.000 s，总耗时 4.51 s（3 s 延迟 + 1 s 录制 + 启动） |
| 延迟中取消（独立进程） | `record --delay 15 …` + 另一终端 `record --stop` | `已向独立录制进程（PID …）发送停止请求`、`已取消录制`，rc=0，停止请求延迟 0.38 s，无输出/临时文件 |
| 等待门户 Start 时取消 | 删除恢复令牌后发起录制，KDE 共享对话框弹出（AT-SPI 确认）→ SIGINT | 0.11 s 退出，rc=0，对话框消失（0 帧），`已取消录制`，无输出文件 |
| 无令牌授权 | 删除令牌后发起录制 | KDE「共享屏幕」对话框出现并等待；通过 AT-SPI 点击 `共享完整工作区` 后成功录制，门户写回新令牌 |
| 系统声音（MP4） | `paplay` 播放 90 s 440 Hz 立体声测试音；`--audio system ... --duration 2` | 计划 `系统声音（来源 alsa_output...hdmi-stereo.monitor）`；视频 h264 30 帧 2.000 s + AAC 48 kHz 立体声 2.000 s；`volumedetect` mean −24.1 dB / max −20.9 dB |
| 系统声音（WebM） | 同上 `--format webm` | vp9 + opus 48 kHz 立体声，容器时长 2.008 s，mean −24.2 dB |
| 分应用音频 | `--audio system --audio-app paplay`（MP4，2 s） | 计划 `分应用音频（paplay — …）（monitor-stream #3691）`，`pw-dump` 链路校验通过；视频 30 帧 2.000 s + AAC 2.000 s，mean −24.1 dB |
| 指定系统声音设备 | `--audio system --system-device alsa_output.pci-0000_00_1f.3.hdmi-stereo` | 正确映射到 `.monitor` 并录制成功 |
| 空闲输出 | `--audio system`，无任何应用播放 | 成功；音轨为静音（mean −91.0 dB），AAC 与视频均 1.000 s |
| 参数校验（均为显式中文错误、退出码 1、不产生文件） | `--delay 61`、`--fps 0`、`--duration 0`、`--region 1,2,3`、`--audio loud`、`--audio mic`（默认输入是 monitor）、`--audio both`（无真实麦克风）、`--audio system --audio-app Spotify`（未在播放）、`--system-device no_such_sink`、`--mic-device no_such_mic`、`--mic-device <monitor>` | 全部符合预期 |

### 守护进程实测（systemd-run 方式）

- `wayrecording start` → `ActiveState=active`，单元 `app-wayrecording.service`，`ExecStart=... wayrecording daemon`；日志 `tray icon registered`、`daemon ready`；重复 `start` 提示「守护进程已在运行」；`stop`（空闲时）立刻退出；未运行时 `stop` 提示「未运行」。
- `ping` → `OK pong`；`record` 开始（回复含路径、格式、fps、音频模式、延迟）；再次 `record` 或 `record-stop` 停止并生成有效文件。
- 配置热重载：守护进程运行中把 `format` 改为 `webm`、`fps` 改为 10、`delay_secs` 改为 3，不重启直接触发 `record` → 生成 `WayRecording_..._18-17-23.webm`（vp9 4600×1920 15 fps→下次 10 fps 生效），后续回复/日志显示 `fps=10`、`delay=3s`；再改回 `mp4`、`delay=0`、`fps=20` 同样立即生效（文件 h264 20 fps，78 帧 3.90 s）。
- 延迟通知（`dbus-monitor` 抓包）：`录制倒计时` 3 次（`录制将在 3 / 2 / 1 秒后开始…`，`replaces_id` 复用 104）→ `录制已开始`（同 id）→ `录制完成`（同 id，摘要含路径/尺寸/fps/时长/帧数）。配置 `delay_secs` 3 时录制端点：`OK 开始录制 → …（MP4 (H.264)，10 fps，音频：off（不录音），延迟 3 秒）`。
- 延迟期间经 IPC `record-stop` 可取消。
- **采集过程中 `wayrecording stop`**：打印 `WayRecording 守护进程已停止（录制已停止，正在退出）`，0.23 s 返回；守护进程先 `recording saved: … (4600x1920, 20 fps, 78 frames, 3.90s, 0 dropped, audio=[])` 再 `daemon stopped`；文件 ffprobe：h264 20 fps 78 帧 3.900 s 可播放。
- 采集过程中 `wayrecording record --stop`（CLI 发 IPC）：打印 `已请求停止录制`，随后日志 `recording saved: … (30 fps, 67 frames, 2.23s)`，文件 h264 30 fps 67 帧 2.233 s。
- **全局快捷键**：日志 `GlobalShortcuts portal version 2` → `CreateSession` 成功后 KDE 弹出「已请求全局快捷方式」确认框（AT-SPI 读取标题与内容，点击「确定」）→ 日志 `bound shortcuts: ... id "record", description "录制屏幕（开始/停止）", trigger_description "Ctrl+Shift+2"`、`listening for global shortcut activations (trigger CTRL+SHIFT+2)`；KGlobalAccel 中组件 `wayrecording` 下有动作 `record`。触发：`qdbus6 org.kde.kglobalaccel /component/wayrecording org.kde.kglobalaccel.Component.invokeShortcut record` 两次 —— 第一次开始录制（弹出 KDE 共享对话框，经 AT-SPI 点 `共享完整工作区` 后进入采集并保存 `WayRecording_..._18-16-51.mp4`，4600×1920 15 fps 60 帧 4.00 s），第二次停止并保存。真实物理按键 `Ctrl+Shift+2` 是否触发取决于 KDE 实际键位绑定（测试 `Ctrl+Shift+2` 在 KDE 里可能被其它组件占用；可换 `hotkey_record` 后重启 daemon）。
- **托盘**：`tray icon registered` 无报错（StatusNotifierItem over D-Bus）；菜单动态逻辑与 `refresh` 在录制开始/结束时刷新（本轮以 IPC/快捷键等价路径验证了状态切换与文件产出；未做鼠标点击托盘的 GUI 自动化）。
- **IPC `settings` / 设置 GUI**：`settings` 命令返回 `OK 已打开设置窗口`，分离进程出现且设置窗打开期间 `ping` 仍返回 `OK pong`；点击「关闭」进程退出。

### 设置界面实测（AT-SPI）

- `wayrecording settings` 启动后 AT-SPI 可读取应用 `wayrecording` 窗口「WayRecording 设置」，全部控件与说明可见（保存目录/浏览…、文件名模板、录制格式、帧率、鼠标指针、录制声音、系统声音设备、麦克风设备、分应用音频/刷新列表/手动应用名、延迟开始、录制快捷键、桌面通知、恢复默认/保存/关闭）。
- 加载值正确：窗口读出 `CTRL+SHIFT+2`、模板 `WayRecording_%Y-%m-%d_%H-%M-%S`、保存目录与当前配置一致；fps 数字框 = 配置值 20，延迟 = 0；音频下拉当前项「不录音」，系统声音设备「默认输出（跟随系统默认输出）」（本机只有一个 sink），麦克风「默认输入（跟随系统默认输入）」，分应用「全部系统声音」。
- 「恢复默认」→「保存」：控件恢复默认值，底部出现 `✓ 已保存到 /home/leebro/.config/wayrecording/config.toml（18:20:11）；将在下次开始录制时生效`，磁盘配置变为 `output_dir = "~/Videos/WayRecording"`、`fps = 30` 等默认值。
- 快捷键填写 `X` →「保存」：弹出错误对话框（Error 图标 + `快捷键「X」无效。规则（与 WayPin 相同）：…`），配置文件 `hotkey_record` 保持 `CTRL+SHIFT+2` 未被改写；点 OK 关闭提示。改回 `CTRL+SHIFT+2` 后再「保存」成功。
- 「关闭」按钮可正常退出进程（AT-SPI 点击）。

### `doctor` 输出（节选实测）

```
WayRecording 0.1.0 诊断
...
门户恢复令牌: 3 个（/home/leebro/.local/share/wayrecording/screencast）
XDG_SESSION_TYPE = wayland / XDG_CURRENT_DESKTOP = KDE / WAYLAND_DISPLAY = wayland-0 ...
--- 外部工具 ---
工具 ffmpeg: 可用（编码与音频合并（必需））
工具 pactl / parecord / pw-dump / wpctl / systemd-run / notify-send: 可用
录屏 ffmpeg: ffmpeg version 8.0.1-3ubuntu2 ...（MP4 视频=libx264 / 音频=aac，WebM 视频=libvpx-vp9 / 音频=libopus（备选 libvorbis），GIF=gif）
--- 音频环境（pactl） ---
默认输出 sink: alsa_output.pci-0000_00_1f.3.hdmi-stereo
默认输入 source: alsa_output.pci-0000_00_1f.3.hdmi-stereo.monitor
输出设备: Built-in Audio Digital Stereo (HDMI) — alsa_output...
麦克风输入: （无真实输入设备；默认输入可能是系统声音回环，mic/both 模式会明确报错）
正在播放的应用: （无）
--- 配置 ---
格式=mp4 帧率=30 ... 音频=off（不录音）... 延迟=0 秒 快捷键=CTRL+SHIFT+2 通知=开启
...
```

### `autostart`

`autostart on` 写入 `~/.config/autostart/wayrecording.desktop`（`Exec="<当前可执行文件绝对路径>" daemon`，且 `NoDisplay=true`、`X-GNOME-Autostart-enabled=true`），`doctor` 显示已开启；`autostart off` 删除文件并提示已关闭（测试后已恢复为未开启）。

---

## 已知限制与注意事项

1. **麦克风（`mic` / `both`）没有真实麦克风做端到端验证**：本机只有 HDMI 输出的 monitor 源，没有任何真实输入设备。已验证：默认输入是 monitor 时 `mic`/`both` 明确报错（CLI 退出 1 / 无输出文件）；指定不存在设备、指定 monitor 作为 mic 均明确报错；`both` 的混流参数（`amix` + 对齐）由单元测试覆盖；设计上 `both` = 系统声音 monitor + 麦克风 source 两路 parecord 后用 `amix` 混合。真实麦克风采集与混音尚未在硬件上跑通。
2. **`both` 的成功路径未做 E2E**：同上，仅有单元测试（`plan_both_mixes_system_and_mic`、amix `mux_args` 测试）。
3. **分应用音频的中途变化不跟踪**：只对开始录制那一刻正在播放（未 cork）的匹配 sink-input 启动 `parecord --monitor-stream`；录到一半应用暂停/关闭不会自动停止或切换（helper 仍正常运行，输出静音或到流结束）；新启动的匹配应用不会自动加入。重启录制后重新计算。
4. **空闲输出录到静音是正常的**：`--audio system` 在没有应用播放时仍能成功，音轨是静音（mean −91 dB），这不是错误；只有 `--audio-app` 指定的应用完全找不到时才会明确报错。
5. **`pw-dump` 校验依赖外部工具**：缺失或输出异常时仅记录 warning 并跳过校验（不阻塞录制）；连接校验有 10×120ms 重试窗口，极慢的音频栈可能导致误报失败。
6. **快捷键首次绑定会弹 KDE 确认框**，且 `hotkey_record` 修改需重启守护进程；若目标按键已被 KDE 其它组件占用，门户/系统可能实际绑定失败或冲突，需要在系统设置里确认。没有桌面条目 `~/.local/share/applications/wayrecording.desktop` 时，systemd-run 起的守护进程注册 GlobalShortcuts 会被门户拒绝（`An app id is required`），托盘与 IPC 仍正常。
7. **恢复令牌按 app id 区分**：`systemd-run --unit=app-wayrecording` 启动的守护进程使用 `wayrecording.token`；在终端里直接跑 `wayrecording record` 的 app id 可能是 `default`（取决于进程 cgroup）。首次使用某 app id 录制时 KDE 会弹一次共享选择对话框，授权后保存令牌供下次免弹框使用。这是 XDG 门户的设计，不是 bug。
8. **KDE 共享对话框默认不是整工作区**：首次没有令牌时用户需在 KDE 对话框里选择「共享完整工作区」或某个屏幕；脚本自动化可借助 AT-SPI 点击（本次测试即用 `python3-gi` + `Atspi` 的 `do_action` 点击按钮）。
9. **GIF 忽略音频**（按需求）：即使 `--audio system` 也会在日志中提示并只生成 GIF。
10. **`--region` 使用逻辑工作区坐标**，在缩放/多显示器下相对 PipeWire 工作区整帧的左上角；越界会报错（W/H 必须 >0 且不超过帧尺寸）。
11. **托盘菜单点击未做自动化**：验证了 ksni 托盘注册（日志 `tray icon registered`）与菜单项构建；录制状态切换/设置/退出通过 IPC 与快捷键等价路径实测。
12. **延迟与取消的竞态窗口**：等待门户 `Start` 时取消依赖关闭 portal 会话让 `Start` 尽快返回（约 2 秒超时后退出 130）；某些门户后端若不响应会话关闭，可能要等到门户返回才退出，但不会开始采集。
13. 测试机没有物理麦克风、测试中使用的 440 Hz 测试音是临时生成文件（已清理）；测试产物、临时脚本均放在 `/tmp/opencode` 下，测试后已全部删除。

---

## 清理与当前状态

- 测试结束后已删除 `/tmp/opencode/wr-test`、`/tmp/opencode/audio-exp`、AT-SPI/IPC 辅助脚本；无残留 `wayrecording` / `ffmpeg` / `parecord` / `paplay` 进程；守护进程已停止；`~/.local/share/wayrecording`（测试期间产生的门户令牌）已删除，首次运行时自动重建。
- `~/.config/wayrecording/config.toml` 保留为默认配置（与初次运行生成的一致）。
- `~/.local/share/applications/wayrecording.desktop` 保留（门户识别 app id 与 GlobalShortcuts 需要，见「安装」）。
- `/home/leebro/WORKPLACE/Rust/waypin` 与 `/tmp/opencode/waypin-v020-ref` 未被修改；WayPin 守护进程未被停止或改动（仅在前台运行过 `wayrecording` 自己的守护进程 `app-wayrecording.service`）。
- 未创建/推送任何 GitHub 仓库；可选在本地 `git init` 并做初始提交（仅本地）。
