use crate::event::{SaveCommand, SaveTx};
use crate::model::{ClipEntry, Settings};
use std::fs;
use std::path::PathBuf;
use std::sync::mpsc;
use std::time::Duration;

fn data_dir() -> PathBuf {
    dirs::data_dir()
        .unwrap_or_else(|| dirs::home_dir().unwrap_or_else(|| PathBuf::from(".")))
        .join("clipboard-manager")
}

fn history_path() -> PathBuf {
    data_dir().join("history.json")
}

fn settings_path() -> PathBuf {
    data_dir().join("settings.json")
}

pub fn load_entries() -> Vec<ClipEntry> {
    fs::read_to_string(history_path())
        .ok()
        .and_then(|s| serde_json::from_str::<Vec<ClipEntry>>(&s).ok())
        .unwrap_or_default()
}

pub fn load_settings() -> Settings {
    fs::read_to_string(settings_path())
        .ok()
        .and_then(|s| serde_json::from_str::<Settings>(&s).ok())
        .unwrap_or_default()
}

pub fn save_entries(entries: &[ClipEntry]) {
    if let Ok(json) = serde_json::to_string_pretty(entries) {
        if let Err(e) = fs::write(history_path(), json) {
            eprintln!("保存历史失败: {e}");
        }
    }
}

pub fn save_settings(settings: &Settings) {
    if let Ok(json) = serde_json::to_string_pretty(settings) {
        if let Err(e) = fs::write(settings_path(), json) {
            eprintln!("保存设置失败: {e}");
        }
    }
}

/// 启动后台保存线程：对短时间内的连续变更做防抖合并，避免频繁磁盘 IO。
pub fn spawn_saver() -> SaveTx {
    let (tx, rx) = mpsc::channel::<SaveCommand>();
    std::thread::spawn(move || {
        let _ = fs::create_dir_all(data_dir());

        let mut pending_entries: Option<Vec<ClipEntry>> = None;
        let mut pending_settings: Option<Settings> = None;

        loop {
            match rx.recv_timeout(Duration::from_millis(300)) {
                Ok(cmd) => match cmd {
                    SaveCommand::Entries(e) => pending_entries = Some(e),
                    SaveCommand::Settings(s) => pending_settings = Some(s),
                },
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    if let Some(e) = pending_entries.take() {
                        save_entries(&e);
                    }
                    if let Some(s) = pending_settings.take() {
                        save_settings(&s);
                    }
                    break;
                }
            }

            // 收到变更后，再收集一小段时间内的其他变更合并成一次写入。
            while let Ok(cmd) = rx.recv_timeout(Duration::from_millis(180)) {
                match cmd {
                    SaveCommand::Entries(e) => pending_entries = Some(e),
                    SaveCommand::Settings(s) => pending_settings = Some(s),
                }
            }
            if let Some(e) = pending_entries.take() {
                save_entries(&e);
            }
            if let Some(s) = pending_settings.take() {
                save_settings(&s);
            }
        }
    });
    tx
}
