//! 线程间通信：工作线程 → 主线程的事件，以及主线程 → 工作线程的命令。

use crate::model::{ClipEntry, Settings};
use std::path::PathBuf;
use std::sync::mpsc;
use std::sync::Arc;

/// 工作线程 → 主线程
#[derive(Debug)]
pub enum AppEvent {
    /// 发现新文本（`truncated` 表示原文超过上限被截断）
    NewText { text: String, truncated: bool },
    /// 发现新图片（图片已由 I/O 线程写入磁盘）
    NewImage {
        file: String,
        thumb: String,
        width: u32,
        height: u32,
        bytes: u64,
    },
    /// 预览图已由 I/O 线程解码并降采样，主线程只需上传纹理
    PreviewReady { id: u64, width: u32, height: u32, rgba: Vec<u8> },
    /// 预览图解码失败（文件损坏或已删除）
    PreviewFailed { id: u64 },
    /// 托盘菜单：清空历史
    ClearHistory,
    /// 托盘菜单：退出程序
    Quit,
    /// 后台发生错误，展示给用户
    Notify(String),
}

/// 主线程 → I/O 线程
#[derive(Debug)]
pub enum IoCommand {
    /// 请求读取当前剪贴板（由 Win32 消息线程在收到剪贴板更新时发出）
    Probe,
    /// 把文本写入剪贴板，并登记以避免回环记录
    CopyText(String),
    /// 把图片写入剪贴板
    CopyImage(PathBuf),
    /// 解码原图并降采样，用于预览窗口
    LoadPreview { id: u64, path: PathBuf },
    /// 把剪贴板内容粘贴到指定窗口（模拟 Ctrl+V）
    PasteToWindow(isize),
    /// 重置去重基线（清空历史后调用，使当前剪贴板内容再次可被记录）
    ResetBaseline,
    /// 更新设置（监听开关 / 图片捕获开关）
    Settings(Settings),
    /// 删除图片文件
    DeleteFiles(Vec<PathBuf>),
    /// 退出
    Shutdown,
}

/// 主线程 → Win32 消息线程
#[derive(Debug)]
pub enum TrayCommand {
    /// 动态注册或注销全局热键
    SetHotkey(bool),
}

/// 主线程 → 后台保存线程
#[derive(Debug)]
pub enum SaveCommand {
    /// 历史快照：传 `Arc` 而非副本，保存线程与主线程共享同一份数据
    Entries(Arc<Vec<ClipEntry>>),
    Settings(Settings),
}

pub type EventTx = mpsc::Sender<AppEvent>;
pub type EventRx = mpsc::Receiver<AppEvent>;
pub type IoTx = mpsc::Sender<IoCommand>;
pub type IoRx = mpsc::Receiver<IoCommand>;
pub type TrayTx = mpsc::Sender<TrayCommand>;
pub type TrayRx = mpsc::Receiver<TrayCommand>;
pub type SaveTx = mpsc::Sender<SaveCommand>;
