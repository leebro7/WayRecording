//! System tray icon (StatusNotifierItem via ksni).
//!
//! Menu: dynamic 「开始录制 / 停止录制」, 「设置…」, 「退出 WayRecording」.
//! `refresh()` is called by the recorder whenever the recording state changes.

use ksni::blocking::{Handle, TrayMethods};
use ksni::menu::{MenuItem, StandardItem};
use std::sync::{Arc, Mutex};

static TRAY_HANDLE: Mutex<Option<Handle<WayRecordingTray>>> = Mutex::new(None);

pub struct WayRecordingTray {
    on_command: Arc<dyn Fn(&str) + Send + Sync>,
    recording: bool,
}

impl ksni::Tray for WayRecordingTray {
    fn id(&self) -> String {
        "wayrecording".into()
    }

    fn title(&self) -> String {
        if self.recording {
            "WayRecording 录屏（正在录制）".into()
        } else {
            "WayRecording 录屏".into()
        }
    }

    fn icon_name(&self) -> String {
        if self.recording {
            "media-record-symbolic".into()
        } else {
            "media-record".into()
        }
    }

    fn icon_pixmap(&self) -> Vec<ksni::Icon> {
        vec![tray_icon(32, self.recording)]
    }

    fn activate(&mut self, _x: i32, _y: i32) {
        // Left click toggles recording, like the shortcut.
        (self.on_command)(if self.recording { "record-stop" } else { "record" });
    }

    fn menu(&self) -> Vec<MenuItem<Self>> {
        let cmd = |c: &'static str| -> Box<dyn Fn(&mut Self) + Send> {
            let on_command = self.on_command.clone();
            Box::new(move |_t: &mut Self| on_command(c))
        };
        vec![
            StandardItem {
                label: if self.recording {
                    "停止录制".into()
                } else {
                    "开始录制".into()
                },
                activate: cmd(if self.recording { "record-stop" } else { "record" }),
                ..Default::default()
            }
            .into(),
            StandardItem {
                label: if self.recording {
                    "● 状态：录制中（含倒计时/等待授权）".into()
                } else {
                    "○ 状态：空闲".into()
                },
                enabled: false,
                ..Default::default()
            }
            .into(),
            MenuItem::Separator,
            StandardItem {
                label: "设置…".into(),
                activate: cmd("settings"),
                ..Default::default()
            }
            .into(),
            MenuItem::Separator,
            StandardItem {
                label: "退出 WayRecording".into(),
                activate: cmd("quit"),
                ..Default::default()
            }
            .into(),
        ]
    }
}

/// Spawn the tray in the background. Returns a handle that can be used to
/// refresh the menu, or an error if no StatusNotifierWatcher is available.
pub fn spawn(
    on_command: Arc<dyn Fn(&str) + Send + Sync>,
) -> Result<Handle<WayRecordingTray>, ksni::Error> {
    let tray = WayRecordingTray {
        on_command,
        recording: crate::record::is_recording(),
    };
    let handle = tray.assume_sni_available(true).spawn()?;
    if let Ok(mut slot) = TRAY_HANDLE.lock() {
        *slot = Some(handle.clone());
    }
    Ok(handle)
}

/// Rebuild the tray menu after the recording state changed (no-op in CLI
/// processes that never spawned a tray, or if ksni's service thread is gone).
pub fn refresh() {
    let recording = crate::record::is_recording();
    let handle = match TRAY_HANDLE.lock() {
        Ok(slot) => slot.clone(),
        Err(e) => e.into_inner().clone(),
    };
    if let Some(handle) = handle {
        // `update` blocks until the ksni service thread handles it; spawning
        // this from ksni's own thread could deadlock, so only update from
        // recorder / command threads.
        let _ = handle.update(move |tray: &mut WayRecordingTray| {
            tray.recording = recording;
        });
    }
}

/// Render a simple 32x32 icon: rounded dark square with a red record dot
/// (ringed white while idle).
pub fn tray_icon(size: i32, recording: bool) -> ksni::Icon {
    let w = size.max(8);
    let h = w;
    let mut data = vec![0u8; (w * h * 4) as usize];
    let s = w as f64;
    let r = s * 0.22;
    let put = |data: &mut Vec<u8>, x: i32, y: i32, (a, rr, gg, bb): (u8, u8, u8, u8)| {
        if x < 0 || y < 0 || x >= w || y >= h {
            return;
        }
        let i = ((y * w + x) * 4) as usize;
        data[i] = a;
        data[i + 1] = rr;
        data[i + 2] = gg;
        data[i + 3] = bb;
    };
    // Rounded square background with vertical gradient (slate).
    for y in 0..h {
        for x in 0..w {
            let px = x as f64 + 0.5;
            let py = y as f64 + 0.5;
            let dx = (px - r).max(0.0).max(px - (s - r));
            let dy = (py - r).max(0.0).max(py - (s - r));
            let inside = if dx > 0.0 && dy > 0.0 {
                dx * dx + dy * dy <= r * r
            } else {
                true
            };
            if inside {
                let t = py / s;
                let rr = (0.13 + 0.06 * t) * 255.0;
                let gg = (0.15 + 0.07 * t) * 255.0;
                let bb = (0.19 + 0.08 * t) * 255.0;
                put(&mut data, x, y, (255, rr as u8, gg as u8, bb as u8));
            }
        }
    }
    let cx = s / 2.0;
    let cy = s / 2.0;
    // White outer ring, red dot inside. While recording the dot grows.
    let ring_r = s * 0.30;
    let dot_r = if recording { s * 0.22 } else { s * 0.16 };
    let ring_th = (s * 0.055).max(1.2);
    for y in 0..h {
        for x in 0..w {
            let px = x as f64 + 0.5 - cx;
            let py = y as f64 + 0.5 - cy;
            let d = (px * px + py * py).sqrt();
            if d <= dot_r {
                let t = d / dot_r;
                // Soft red glow for the dot.
                let rr = 232.0 - 20.0 * t;
                let gg = (64.0 - 22.0 * t).max(0.0);
                let bb = (66.0 - 20.0 * t).max(0.0);
                put(&mut data, x, y, (255, rr as u8, gg as u8, bb as u8));
            } else if (d - ring_r).abs() <= ring_th {
                put(&mut data, x, y, (255, 255, 255, 255));
            }
        }
    }
    ksni::Icon {
        width: w,
        height: h,
        data,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn icon_has_expected_size_and_is_not_blank() {
        let icon = tray_icon(32, false);
        assert_eq!(icon.width, 32);
        assert_eq!(icon.height, 32);
        assert_eq!(icon.data.len(), 32 * 32 * 4);
        assert!(icon.data.iter().any(|b| *b != 0));
        let rec = tray_icon(32, true);
        assert_ne!(icon.data, rec.data, "recording state should change the icon");
    }
}
