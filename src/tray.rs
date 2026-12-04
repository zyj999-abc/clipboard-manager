//! Win32 消息线程：托盘图标、全局热键、剪贴板更新监听（事件驱动，零轮询）。
//!
//! 该线程拥有独立的消息循环，负责三件事：
//! 1. 接收 `WM_CLIPBOARDUPDATE` 并通知 I/O 线程读取剪贴板；
//! 2. 托盘图标与全局热键的显示/隐藏切换；
//! 3. 记录上一个前台窗口，供"复制后直接粘贴"使用。

use crate::event::{AppEvent, EventTx, IoCommand, IoTx, TrayCommand, TrayRx};
use eframe::egui;
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows_sys::Win32::System::DataExchange::{
    AddClipboardFormatListener, RemoveClipboardFormatListener,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    RegisterHotKey, SendInput, UnregisterHotKey, INPUT, INPUT_KEYBOARD, KEYBD_EVENT_FLAGS,
    KEYEVENTF_KEYUP, MOD_CONTROL, MOD_SHIFT, VIRTUAL_KEY, VK_CONTROL, VK_V,
};
use windows_sys::Win32::UI::Shell::{
    Shell_NotifyIconW, NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NOTIFYICONDATAW,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyMenu, DispatchMessageW,
    GetCursorPos, GetForegroundWindow, GetMessageW, GetWindowThreadProcessId, IDI_APPLICATION,
    IsIconic, IsWindow, LoadCursorW, LoadIconW, MessageBoxW, MF_STRING, PostMessageW,
    PostQuitMessage, RegisterClassW, SetForegroundWindow, ShowWindow, TrackPopupMenu,
    TranslateMessage, CS_HREDRAW, CS_VREDRAW, IDC_ARROW, MB_ICONWARNING, MB_OK, SW_HIDE,
    SW_RESTORE, TPM_LEFTALIGN, TPM_RIGHTBUTTON, WM_APP, WM_COMMAND, WM_DESTROY, WM_HOTKEY,
    WM_LBUTTONDBLCLK, WM_LBUTTONUP, WM_RBUTTONUP, WNDCLASSW, WS_OVERLAPPEDWINDOW,
};

const WM_CLIPBOARDUPDATE: u32 = 0x031D;
const TRAY_MSG: u32 = WM_APP + 1;
/// 主线程投递命令的消息（命令体从 TRAY_RX 队列中取）
const TRAY_CMD_MSG: u32 = WM_APP + 2;
const HOTKEY_ID: i32 = 1;
const TRAY_ID: u32 = 1;
const ID_SHOW: usize = 1001;
const ID_CLEAR: usize = 1002;
const ID_EXIT: usize = 1003;

static APP_TX: OnceLock<EventTx> = OnceLock::new();
static IO_TX: OnceLock<IoTx> = OnceLock::new();
static CONTEXT: OnceLock<egui::Context> = OnceLock::new();
static VISIBILITY: OnceLock<Arc<AtomicBool>> = OnceLock::new();
static TRAY_HWND: OnceLock<isize> = OnceLock::new();
static TRAY_RX: OnceLock<Mutex<TrayRx>> = OnceLock::new();
/// 全局热键当前是否已成功注册
static HOTKEY_ON: AtomicBool = AtomicBool::new(false);
/// 显示主窗口之前的那个前台窗口，用于"复制后直接粘贴"
static LAST_FOREGROUND: AtomicIsize = AtomicIsize::new(0);

/// 退出前调用：向消息线程投递 WM_DESTROY，触发托盘图标与剪贴板监听的清理。
pub fn request_tray_cleanup() {
    if let Some(hwnd) = TRAY_HWND.get() {
        unsafe {
            PostMessageW(*hwnd as HWND, WM_DESTROY, 0, 0);
        }
    }
}

/// 唤醒消息线程处理命令队列。主线程先把命令 send 进通道，再调用本函数。
pub fn wake() {
    if let Some(hwnd) = TRAY_HWND.get() {
        unsafe {
            PostMessageW(*hwnd as HWND, TRAY_CMD_MSG, 0, 0);
        }
    }
}

/// 上一个非本程序的前台窗口句柄（0 表示未知）。
pub fn last_foreground() -> isize {
    LAST_FOREGROUND.load(Ordering::Relaxed)
}

/// 判断窗口是否属于本进程（主窗口、托盘消息窗口等）。
fn is_own_window(hwnd: HWND) -> bool {
    let mut pid = 0u32;
    unsafe {
        GetWindowThreadProcessId(hwnd, &mut pid);
    }
    pid == std::process::id()
}

/// 记录当前前台窗口（仅当它不属于本进程时）。
///
/// 主线程在失去焦点时调用，这样无论主窗口是通过热键、托盘、开机自启还是
/// Alt+Tab 显示的，"复制后粘贴到上一个窗口"都能拿到正确目标。
pub fn record_foreground() {
    unsafe {
        let fg = GetForegroundWindow();
        if !fg.is_null() && !is_own_window(fg) {
            LAST_FOREGROUND.store(fg as isize, Ordering::Relaxed);
        }
    }
}

/// 显示并聚焦主窗口（主线程需要用户确认时调用）。
pub fn show_window() {
    let (Some(visible), Some(ctx)) = (VISIBILITY.get(), CONTEXT.get()) else {
        return;
    };
    visible.store(true, Ordering::Relaxed);
    ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
    ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
    ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
    ctx.request_repaint();
}

#[allow(clippy::too_many_arguments)]
pub fn spawn_tray(
    app_tx: EventTx,
    io_tx: IoTx,
    tray_rx: TrayRx,
    ctx: egui::Context,
    visible: Arc<AtomicBool>,
    hotkey_enabled: bool,
) {
    let _ = APP_TX.set(app_tx);
    let _ = IO_TX.set(io_tx);
    let _ = CONTEXT.set(ctx);
    let _ = VISIBILITY.set(visible);
    let _ = TRAY_RX.set(Mutex::new(tray_rx));
    std::thread::spawn(move || unsafe {
        run_message_loop(hotkey_enabled);
    });
}

unsafe fn run_message_loop(hotkey_enabled: bool) {
    let hinstance = GetModuleHandleW(std::ptr::null());
    let class_name: Vec<u16> = "ClipMgrTrayClass\0".encode_utf16().collect();
    let window_name: Vec<u16> = "ClipMgrTrayWindow\0".encode_utf16().collect();

    let mut wc: WNDCLASSW = std::mem::zeroed();
    wc.style = CS_HREDRAW | CS_VREDRAW;
    wc.lpfnWndProc = Some(wnd_proc);
    wc.hInstance = hinstance;
    wc.hIcon = LoadIconW(std::mem::zeroed(), IDI_APPLICATION);
    wc.hCursor = LoadCursorW(std::mem::zeroed(), IDC_ARROW);
    wc.lpszClassName = class_name.as_ptr();
    RegisterClassW(&wc);

    let hwnd = CreateWindowExW(
        0,
        class_name.as_ptr(),
        window_name.as_ptr(),
        WS_OVERLAPPEDWINDOW,
        0,
        0,
        0,
        0,
        std::mem::zeroed(),
        std::mem::zeroed(),
        hinstance,
        std::ptr::null(),
    );
    ShowWindow(hwnd, SW_HIDE);
    let _ = TRAY_HWND.set(hwnd as isize);

    // 注册托盘图标
    let mut nid: NOTIFYICONDATAW = std::mem::zeroed();
    nid.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
    nid.hWnd = hwnd;
    nid.uID = TRAY_ID;
    nid.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP;
    nid.uCallbackMessage = TRAY_MSG;
    nid.hIcon = LoadIconW(std::mem::zeroed(), IDI_APPLICATION);
    let tip: Vec<u16> = "剪贴板管理器\0".encode_utf16().collect();
    for (i, ch) in tip.iter().enumerate() {
        if i < nid.szTip.len() {
            nid.szTip[i] = *ch;
        }
    }
    Shell_NotifyIconW(NIM_ADD, &nid);

    // 注册全局热键（失败时明确告知用户，而不是静默失效）
    apply_hotkey(hwnd, hotkey_enabled);

    // 注册剪贴板更新监听（事件驱动，替代轮询）
    AddClipboardFormatListener(hwnd);

    let mut msg: std::mem::MaybeUninit<windows_sys::Win32::UI::WindowsAndMessaging::MSG> =
        std::mem::MaybeUninit::uninit();
    while GetMessageW(msg.as_mut_ptr(), std::mem::zeroed(), 0, 0) > 0 {
        let msg = msg.assume_init_ref();
        TranslateMessage(msg);
        DispatchMessageW(msg);
    }

    RemoveClipboardFormatListener(hwnd);
    Shell_NotifyIconW(NIM_DELETE, &nid);
}

/// 注册或注销全局热键。注册失败通常意味着组合键已被其他程序占用。
fn apply_hotkey(hwnd: HWND, enable: bool) {
    if HOTKEY_ON.load(Ordering::Relaxed) == enable {
        return;
    }
    unsafe {
        if enable {
            let ok = RegisterHotKey(hwnd, HOTKEY_ID, MOD_CONTROL | MOD_SHIFT, 'V' as u32) != 0;
            if ok {
                HOTKEY_ON.store(true, Ordering::Relaxed);
            } else {
                crate::storage::log("全局热键 Ctrl+Shift+V 注册失败（可能已被其他程序占用）");
                send_app_event(AppEvent::Notify(
                    "全局热键注册失败，Ctrl+Shift+V 可能已被其他程序占用".into(),
                ));
            }
        } else {
            UnregisterHotKey(hwnd, HOTKEY_ID);
            HOTKEY_ON.store(false, Ordering::Relaxed);
        }
    }
}

unsafe extern "system" fn wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_CLIPBOARDUPDATE => {
            if let Some(io_tx) = IO_TX.get() {
                let _ = io_tx.send(IoCommand::Probe);
            }
            return 0;
        }
        TRAY_MSG => {
            match lparam as u32 {
                WM_LBUTTONUP | WM_LBUTTONDBLCLK => toggle_visible(hwnd),
                WM_RBUTTONUP => show_menu(hwnd),
                _ => {}
            }
            return 0;
        }
        TRAY_CMD_MSG => {
            drain_commands(hwnd);
            return 0;
        }
        WM_HOTKEY => {
            toggle_visible(hwnd);
            return 0;
        }
        WM_COMMAND => {
            match wparam as u32 as usize & 0xffff {
                ID_SHOW => toggle_visible(hwnd),
                ID_CLEAR => send_app_event(AppEvent::ClearHistory),
                ID_EXIT => send_app_event(AppEvent::Quit),
                _ => {}
            }
            return 0;
        }
        WM_DESTROY => {
            PostQuitMessage(0);
            return 0;
        }
        _ => {}
    }
    DefWindowProcW(hwnd, msg, wparam, lparam)
}

/// 处理主线程投递的命令。
fn drain_commands(hwnd: HWND) {
    let Some(rx) = TRAY_RX.get() else { return };
    let Ok(guard) = rx.lock() else { return };
    while let Ok(cmd) = guard.try_recv() {
        match cmd {
            TrayCommand::SetHotkey(enable) => apply_hotkey(hwnd, enable),
        }
    }
}

fn send_app_event(event: AppEvent) {
    if let Some(tx) = APP_TX.get() {
        let _ = tx.send(event);
    }
    if let Some(ctx) = CONTEXT.get() {
        ctx.request_repaint();
    }
}

/// 切换主窗口显示/隐藏。显示前记录当前前台窗口，供后续"粘贴到上一个窗口"使用。
fn toggle_visible(_hwnd: HWND) {
    let Some(visible) = VISIBILITY.get() else { return };
    let Some(ctx) = CONTEXT.get() else { return };
    let show = !visible.load(Ordering::Relaxed);
    if show {
        record_foreground();
    }
    visible.store(show, Ordering::Relaxed);
    ctx.send_viewport_cmd(egui::ViewportCommand::Visible(show));
    if show {
        ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
        ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
    }
    ctx.request_repaint();
}

unsafe fn show_menu(hwnd: HWND) {
    let menu = CreatePopupMenu();
    let show: Vec<u16> = "显示 / 隐藏\tCtrl+Shift+V\0".encode_utf16().collect();
    let clear: Vec<u16> = "清空历史\0".encode_utf16().collect();
    let exit: Vec<u16> = "退出\0".encode_utf16().collect();
    AppendMenuW(menu, MF_STRING, ID_SHOW, show.as_ptr());
    AppendMenuW(menu, MF_STRING, ID_CLEAR, clear.as_ptr());
    AppendMenuW(menu, MF_STRING, ID_EXIT, exit.as_ptr());

    let mut pt: POINT = std::mem::zeroed();
    GetCursorPos(&mut pt);
    SetForegroundWindow(hwnd);
    TrackPopupMenu(menu, TPM_LEFTALIGN | TPM_RIGHTBUTTON, pt.x, pt.y, 0, hwnd, std::ptr::null());
    DestroyMenu(menu);
}

/// 把剪贴板内容粘贴到指定窗口：切回目标窗口并模拟 Ctrl+V。
///
/// 在 I/O 线程中调用——此时剪贴板内容已经写入完毕，顺序有保证。
/// 逐项校验目标窗口，任何一项不满足就放弃粘贴：宁可不动，也不要把内容
/// 粘进一个陌生窗口。
pub fn paste_to_window(hwnd: isize) {
    if hwnd == 0 {
        return;
    }
    unsafe {
        let target = hwnd as HWND;
        if IsWindow(target) == 0 {
            crate::storage::log("粘贴目标窗口已失效，已取消");
            return;
        }
        if is_own_window(target) {
            crate::storage::log("粘贴目标属于本程序，已取消");
            return;
        }
        if IsIconic(target) != 0 {
            ShowWindow(target, SW_RESTORE);
        }
        SetForegroundWindow(target);
        // Windows 的前台锁定经常让 SetForegroundWindow 失败，必须确认焦点真的到位，
        // 否则按键会发给当前任意有焦点的窗口。
        let mut focused = false;
        for _ in 0..24 {
            if GetForegroundWindow() == target {
                focused = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        if !focused {
            crate::storage::log("目标窗口未获得焦点，已取消模拟粘贴");
            return;
        }
        let inputs = [
            key_input(VK_CONTROL, 0),
            key_input(VK_V, 0),
            key_input(VK_V, KEYEVENTF_KEYUP),
            key_input(VK_CONTROL, KEYEVENTF_KEYUP),
        ];
        let sent = SendInput(
            inputs.len() as u32,
            inputs.as_ptr(),
            std::mem::size_of::<INPUT>() as i32,
        );
        if sent != inputs.len() as u32 {
            crate::storage::log(&format!(
                "模拟粘贴只发送了 {sent}/{} 个按键事件",
                inputs.len()
            ));
        }
    }
}

unsafe fn key_input(vk: VIRTUAL_KEY, flags: KEYBD_EVENT_FLAGS) -> INPUT {
    let mut input: INPUT = std::mem::zeroed();
    input.r#type = INPUT_KEYBOARD;
    input.Anonymous.ki.wVk = vk;
    input.Anonymous.ki.dwFlags = flags;
    input
}

/// 写 / 删注册表 Run 项实现开机自启。
pub fn set_run_at_startup(enabled: bool) {
    use windows_sys::Win32::System::Registry::{
        RegCloseKey, RegDeleteValueW, RegOpenKeyExW, RegSetValueExW, HKEY_CURRENT_USER,
        KEY_SET_VALUE, REG_SZ,
    };
    unsafe {
        let subkey: Vec<u16> =
            "Software\\Microsoft\\Windows\\CurrentVersion\\Run\0".encode_utf16().collect();
        let name: Vec<u16> = "ClipboardManager\0".encode_utf16().collect();
        let mut hkey = std::mem::zeroed();
        if RegOpenKeyExW(HKEY_CURRENT_USER, subkey.as_ptr(), 0, KEY_SET_VALUE, &mut hkey) != 0 {
            crate::storage::log("打开注册表 Run 项失败");
            return;
        }
        if enabled {
            // 路径必须加引号：放在 "Program Files" 这类含空格的目录下时，
            // 不加引号会导致开机启动时把路径截断而失败。
            let exe = std::env::current_exe()
                .map(|p| p.to_string_lossy().to_string())
                .unwrap_or_default();
            let command = format!("\"{exe}\" --minimized");
            let value: Vec<u16> = command.encode_utf16().chain(std::iter::once(0)).collect();
            RegSetValueExW(
                hkey,
                name.as_ptr(),
                0,
                REG_SZ,
                value.as_ptr() as *const u8,
                (value.len() * 2) as u32,
            );
        } else {
            RegDeleteValueW(hkey, name.as_ptr());
        }
        RegCloseKey(hkey);
    }
}

/// 弹出原生提示框（用于启动阶段的致命错误，此时 GUI 尚未建立）。
pub fn message_box(text: &str, caption: &str) {
    let text_w: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
    let caption_w: Vec<u16> = caption.encode_utf16().chain(std::iter::once(0)).collect();
    unsafe {
        MessageBoxW(
            std::mem::zeroed(),
            text_w.as_ptr(),
            caption_w.as_ptr(),
            MB_OK | MB_ICONWARNING,
        );
    }
}
