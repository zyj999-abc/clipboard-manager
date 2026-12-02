//! 线程间通信定义。主线程独占状态，其他线程只发送事件。

use crate::model::{ClipEntry, Settings};
use std::sync::mpsc;

/// 工作线程 → 主线程
#[derive(Debug)]
pub enum AppEvent {
    /// 剪贴板发现新文本（主线程负责分配 id 与构造条目）
    NewText(String),
    /// 托盘右键菜单：清空历史
    ClearHistory,
    /// 托盘右键菜单：退出程序
    Quit,
}

/// 主线程 → 剪贴板监听线程（无锁控制通道）
#[derive(Debug)]
pub enum WatcherControl {
    Settings(Settings),
    /// 程序自己写入剪贴板后，通知监听线程跳过这次内容
    Ignore(String),
}

/// 主线程 → 后台保存线程
#[derive(Debug)]
pub enum SaveCommand {
    Entries(Vec<ClipEntry>),
    Settings(Settings),
}

pub type EventTx = mpsc::Sender<AppEvent>;
pub type ControlTx = mpsc::Sender<WatcherControl>;
pub type SaveTx = mpsc::Sender<SaveCommand>;
