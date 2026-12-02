//! Windows 系统托盘 + 全局热键：独立 Win32 消息循环，只向主线程发事件。

use crate::event::{AppEvent, EventTx};
use eframe::egui;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{RegisterHotKey, MOD_CONTROL, MOD_SHIFT};
use windows_sys::Win32::UI::Shell::{
    Shell_NotifyIconW, NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NOTIFYICONDATAW,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyMenu, DispatchMessageW,
    GetCursorPos, GetMessageW, IDI_APPLICATION, LoadCursorW, LoadIconW, MF_STRING,
    PostQuitMessage, RegisterClassW, SetForegroundWindow, ShowWindow, TrackPopupMenu,
    TranslateMessage, CS_HREDRAW, CS_VREDRAW, IDC_ARROW, SW_HIDE, TPM_LEFTALIGN,
    TPM_RIGHTBUTTON, WM_APP, WM_COMMAND, WM_DESTROY, WM_HOTKEY, WM_LBUTTONDBLCLK, WM_LBUTTONUP,
    WM_RBUTTONUP, WNDCLASSW, WS_OVERLAPPEDWINDOW,
};

const TRAY_MSG: u32 = WM_APP + 1;
const HOTKEY_ID: i32 = 1;
const TRAY_ID: u32 = 1;
const ID_SHOW: usize = 1001;
const ID_CLEAR: usize = 1002;
const ID_EXIT: usize = 1003;

static EVENT_TX: OnceLock<EventTx> = OnceLock::new();
static CONTEXT: OnceLock<egui::Context> = OnceLock::new();
static VISIBILITY: OnceLock<Arc<AtomicBool>> = OnceLock::new();

pub fn spawn_tray(
    tx: EventTx,
    ctx: egui::Context,
    visible: Arc<AtomicBool>,
    hotkey_enabled: bool,
) {
    let _ = EVENT_TX.set(tx);
    let _ = CONTEXT.set(ctx);
    let _ = VISIBILITY.set(visible);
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

    if hotkey_enabled {
        RegisterHotKey(hwnd, HOTKEY_ID, MOD_CONTROL | MOD_SHIFT, 'V' as u32);
    }

    let mut msg: std::mem::MaybeUninit<windows_sys::Win32::UI::WindowsAndMessaging::MSG> =
        std::mem::MaybeUninit::uninit();
    while GetMessageW(msg.as_mut_ptr(), std::mem::zeroed(), 0, 0) > 0 {
        let msg = msg.assume_init_ref();
        TranslateMessage(msg);
        DispatchMessageW(msg);
    }
    Shell_NotifyIconW(NIM_DELETE, &nid);
}

unsafe extern "system" fn wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        TRAY_MSG => {
            match lparam as u32 {
                WM_LBUTTONUP | WM_LBUTTONDBLCLK => toggle_visible(),
                WM_RBUTTONUP => show_menu(hwnd),
                _ => {}
            }
            return 0;
        }
        WM_HOTKEY => {
            toggle_visible();
            return 0;
        }
        WM_COMMAND => {
            match wparam as u32 as usize & 0xffff {
                ID_SHOW => toggle_visible(),
                ID_CLEAR => send_event(AppEvent::ClearHistory),
                ID_EXIT => send_event(AppEvent::Quit),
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

fn send_event(event: AppEvent) {
    if let (Some(tx), Some(ctx)) = (EVENT_TX.get(), CONTEXT.get()) {
        let _ = tx.send(event);
        ctx.request_repaint();
    }
}

fn toggle_visible() {
    let Some(visible) = VISIBILITY.get() else { return };
    let Some(ctx) = CONTEXT.get() else { return };
    let show = !visible.load(Ordering::Relaxed);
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
    TrackPopupMenu(
        menu,
        TPM_LEFTALIGN | TPM_RIGHTBUTTON,
        pt.x,
        pt.y,
        0,
        hwnd,
        std::ptr::null(),
    );
    DestroyMenu(menu);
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
            return;
        }
        if enabled {
            let exe = std::env::current_exe()
                .map(|p| p.to_string_lossy().to_string())
                .unwrap_or_default();
            let value: Vec<u16> = exe.encode_utf16().chain(std::iter::once(0)).collect();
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
