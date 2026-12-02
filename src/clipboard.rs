//! 剪贴板监听：复用单个 Clipboard 实例，事件驱动上报，无锁控制通道。

use crate::event::{AppEvent, EventTx, WatcherControl};
use crate::model::{Settings, MAX_ENTRY_BYTES};
use arboard::Clipboard;
use eframe::egui;
use std::sync::mpsc;
use std::time::Duration;

const TICK_MS: u64 = 80;
const TICKS_PER_POLL: u32 = 5; // 约 400ms 读取一次剪贴板

pub fn spawn_watcher(
    tx: EventTx,
    ctx: egui::Context,
    control_rx: mpsc::Receiver<WatcherControl>,
    initial_settings: Settings,
) {
    std::thread::spawn(move || {
        let mut settings = initial_settings;
        let mut last_text: Option<String> = None;
        let mut clipboard = Clipboard::new().ok();
        let mut ticks = 0u32;

        loop {
            // 处理主线程下发的控制消息（设置变更 / 忽略自身写入）
            while let Ok(ctrl) = control_rx.try_recv() {
                match ctrl {
                    WatcherControl::Settings(s) => settings = s,
                    WatcherControl::Ignore(t) => last_text = Some(t),
                }
            }

            std::thread::sleep(Duration::from_millis(TICK_MS));
            ticks += 1;
            if ticks < TICKS_PER_POLL {
                continue;
            }
            ticks = 0;

            if !settings.listen_enabled {
                continue;
            }

            if clipboard.is_none() {
                clipboard = Clipboard::new().ok();
            }
            let Some(cb) = clipboard.as_mut() else { continue };

            let text = match cb.get_text() {
                Ok(t) => t,
                Err(_) => {
                    clipboard = None;
                    continue;
                }
            };
            if text.is_empty() || text.len() > MAX_ENTRY_BYTES {
                continue;
            }
            if last_text.as_deref() == Some(text.as_str()) {
                continue;
            }
            last_text = Some(text.clone());

            if tx.send(AppEvent::NewText(text)).is_ok() {
                ctx.request_repaint();
            }
        }
    });
}
