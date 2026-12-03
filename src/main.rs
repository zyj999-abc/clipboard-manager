// GUI 子系统：避免在没有控制台的环境下附带一个控制台窗口，
// 也避免 stdout 写入失败。
#![windows_subsystem = "windows"]

mod app;
mod clipboard;
mod event;
mod font;
mod model;
mod storage;
#[cfg(windows)]
mod tray;

use app::App;
use event::{AppEvent, IoCommand};
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::sync::{mpsc, Arc};

fn main() -> eframe::Result<()> {
    storage::ensure_dirs();

    let settings = storage::load_settings();
    let entries = storage::load_entries();
    let next_id = entries.iter().map(|e| e.id).max().unwrap_or(0) + 1;
    let minimized = std::env::args().any(|arg| arg == "--minimized");
    let visible = Arc::new(AtomicBool::new(!minimized));
    let data_dir: PathBuf = dirs::data_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join("clipboard-manager");

    let (event_tx, event_rx) = mpsc::channel::<AppEvent>();
    let (io_tx, io_rx) = mpsc::channel::<IoCommand>();
    let save_tx = storage::spawn_saver();

    // I/O 线程：剪贴板读写、图片编码（事件驱动，无轮询）
    clipboard::spawn_io_thread(io_rx, event_tx.clone(), settings.clone());

    let hotkey_enabled = settings.hotkey_enabled;
    let options = eframe::NativeOptions {
        viewport: eframe::egui::ViewportBuilder::default()
            .with_title("剪贴板管理器")
            .with_inner_size([500.0, 700.0])
            .with_min_inner_size([360.0, 440.0])
            .with_visible(!minimized)
            .with_close_button(false),
        ..Default::default()
    };

    eframe::run_native(
        "剪贴板管理器",
        options,
        Box::new(move |cc| {
            // 安装中文字体：egui 默认字体不含汉字，不装的话整个界面是方框。
            font::install(&cc.egui_ctx);

            // Win32 消息线程：托盘 + 热键 + 剪贴板更新监听（用真正的 egui Context）
            #[cfg(windows)]
            tray::spawn_tray(
                event_tx.clone(),
                io_tx.clone(),
                cc.egui_ctx.clone(),
                visible.clone(),
                hotkey_enabled,
            );
            #[cfg(not(windows))]
            let _ = (event_tx, hotkey_enabled);

            // 触发一次读取（基线已在 I/O 线程启动时建立，不会记录启动前内容）
            let _ = io_tx.send(IoCommand::Probe);

            Ok(Box::new(App::new(
                event_rx,
                save_tx,
                io_tx,
                visible,
                data_dir,
                entries,
                settings,
                next_id,
            )))
        }),
    )
}
