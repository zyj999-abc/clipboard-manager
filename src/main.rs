mod app;
mod clipboard;
mod event;
mod model;
mod storage;
#[cfg(windows)]
mod tray;

use app::App;
use event::{AppEvent, IoCommand, TrayCommand};
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::sync::{mpsc, Arc};

fn main() -> eframe::Result<()> {
    storage::ensure_dirs();
    storage::install_panic_hook();

    // 单实例保护：重复启动会抢同一个托盘位置并互相覆盖剪贴板监听
    #[cfg(windows)]
    if !single_instance() {
        return Ok(());
    }

    let settings = storage::load_settings();
    let (entries, history_ok) = storage::load_entries();
    let next_id = entries.iter().map(|e| e.id).max().unwrap_or(0) + 1;
    let minimized = std::env::args().any(|arg| arg == "--minimized");
    let visible = Arc::new(AtomicBool::new(!minimized));
    let data_dir: PathBuf = storage::data_dir();
    storage::log(&format!(
        "启动：{} 条历史，minimized={minimized}",
        entries.len()
    ));

    let (event_tx, event_rx) = mpsc::channel::<AppEvent>();
    let (io_tx, io_rx) = mpsc::channel::<IoCommand>();
    let (tray_tx, tray_rx) = mpsc::channel::<TrayCommand>();
    let save_tx = storage::spawn_saver();

    let hotkey_enabled = settings.hotkey_enabled;
    let options = eframe::NativeOptions {
        viewport: eframe::egui::ViewportBuilder::default()
            .with_title("剪贴板管理器")
            .with_inner_size([520.0, 720.0])
            .with_min_inner_size([380.0, 480.0])
            .with_visible(!minimized)
            .with_close_button(false),
        ..Default::default()
    };

    eframe::run_native(
        "剪贴板管理器",
        options,
        Box::new(move |cc| {
            let ctx = cc.egui_ctx.clone();
            // I/O 线程：剪贴板读写、图片编码与预览解码（事件驱动，无轮询）。
            // 传入 ctx 是必须的：后台事件发出后要请求重绘，否则窗口隐藏时
            // 主线程的 update() 不会执行，新内容永远不会被处理。
            clipboard::spawn_io_thread(io_rx, event_tx.clone(), settings.clone(), ctx.clone());

            // Win32 消息线程：托盘 + 热键 + 剪贴板更新监听（用真正的 egui Context）
            #[cfg(windows)]
            tray::spawn_tray(
                event_tx.clone(),
                io_tx.clone(),
                tray_rx,
                ctx,
                visible.clone(),
                hotkey_enabled,
            );
            #[cfg(not(windows))]
            let _ = (event_tx, tray_rx, hotkey_enabled);

            // 触发一次读取（基线已在 I/O 线程启动时建立，不会记录启动前内容）
            let _ = io_tx.send(IoCommand::Probe);

            Ok(Box::new(App::new(
                event_rx,
                save_tx,
                io_tx,
                tray_tx,
                visible,
                data_dir,
                entries,
                settings,
                next_id,
                history_ok,
            )))
        }),
    )
}

/// 创建命名互斥量实现单实例。返回 false 表示已有实例在运行。
#[cfg(windows)]
fn single_instance() -> bool {
    use windows_sys::Win32::Foundation::{GetLastError, ERROR_ALREADY_EXISTS};
    use windows_sys::Win32::System::Threading::CreateMutexW;

    let name: Vec<u16> = "Local\\ClipboardManagerSingleInstance\0"
        .encode_utf16()
        .collect();
    unsafe {
        // 句柄故意不释放：进程存活期间一直持有互斥量
        let handle = CreateMutexW(std::ptr::null(), 1, name.as_ptr());
        if handle.is_null() {
            // 无法创建互斥量时不阻断启动，宁可多开也不要打不开
            storage::log("创建单实例互斥量失败，跳过单实例检查");
            return true;
        }
        if GetLastError() == ERROR_ALREADY_EXISTS {
            storage::log("检测到已有实例运行，本次启动退出");
            tray::message_box(
                "剪贴板管理器已在运行。\n\n请使用系统托盘图标或 Ctrl+Shift+V 打开。",
                "剪贴板管理器",
            );
            return false;
        }
    }
    true
}
