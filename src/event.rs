//! 线程间通信：工作线程 → 主线程的事件，以及主线程 → 工作线程的命令。

use crate::model::{ClipEntry, Settings};
use std::path::PathBuf;
use std::sync::mpsc;

/// 工作线程 → 主线程
#[derive(Debug)]
pub enum AppEvent {
    /// 发现新文本
    NewText(String),
    /// 发现新图片（图片已由 I/O 线程写入磁盘）
    NewImage {
        file: String,
        thumb: String,
        width: u32,
        height: u32,
        bytes: u64,
    },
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
    /// 重置去重基线（清空历史后调用，使当前剪贴板内容再次可被记录）
    ResetBaseline,
    /// 更新设置（监听开关 / 图片捕获开关）
    Settings(Settings),
    /// 删除图片文件
    DeleteFiles(Vec<PathBuf>),
    /// 退出
    Shutdown,
}

/// 主线程 → 后台保存线程
#[derive(Debug)]
pub enum SaveCommand {
    Entries(Vec<ClipEntry>),
    Settings(Settings),
}

pub type EventTx = mpsc::Sender<AppEvent>;
pub type EventRx = mpsc::Receiver<AppEvent>;
pub type IoTx = mpsc::Sender<IoCommand>;
pub type IoRx = mpsc::Receiver<IoCommand>;
pub type SaveTx = mpsc::Sender<SaveCommand>;
