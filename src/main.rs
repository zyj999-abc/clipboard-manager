mod app;
mod clipboard;
mod event;
mod model;
mod storage;
#[cfg(windows)]
mod tray;

use app::App;
use std::sync::atomic::AtomicBool;
use std::sync::{mpsc, Arc};

fn main() -> eframe::Result<()> {
    let settings = storage::load_settings();
    let entries = storage::load_entries();
    let next_id = entries.iter().map(|e| e.id).max().unwrap_or(0) + 1;
    let minimized = std::env::args().any(|arg| arg == "--minimized");
    let visible = Arc::new(AtomicBool::new(!minimized));

    let (event_tx, event_rx) = mpsc::channel();
    let (control_tx, control_rx) = mpsc::channel();
    let save_tx = storage::spawn_saver();

    let options = eframe::NativeOptions {
        viewport: eframe::egui::ViewportBuilder::default()
            .with_title("剪贴板管理器")
            .with_inner_size([480.0, 680.0])
            .with_min_inner_size([360.0, 440.0])
            .with_visible(!minimized)
            // 隐藏按钮由 UI 提供（点 X 会真退出，不适合常驻托盘的工具）
            .with_close_button(false),
        ..Default::default()
    };

    eframe::run_native(
        "剪贴板管理器",
        options,
        Box::new(move |cc| {
            let ctx = cc.egui_ctx.clone();
            clipboard::spawn_watcher(event_tx.clone(), ctx.clone(), control_rx, settings.clone());
            #[cfg(windows)]
            tray::spawn_tray(event_tx.clone(), ctx, visible.clone(), settings.hotkey_enabled);
            #[cfg(not(windows))]
            let _ = (&event_tx, &visible);
            Ok(Box::new(App::new(
                event_rx,
                save_tx,
                control_tx,
                visible,
                entries,
                settings,
                next_id,
            )))
        }),
    )
}
