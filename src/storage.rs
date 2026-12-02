use crate::event::{SaveCommand, SaveTx};
use crate::model::{ClipEntry, LegacyEntry, Settings};
use std::fs;
use std::path::PathBuf;
use std::sync::mpsc;
use std::time::Duration;

fn data_dir() -> PathBuf {
    dirs::data_dir()
        .unwrap_or_else(|| dirs::home_dir().unwrap_or_else(|| PathBuf::from(".")))
        .join("clipboard-manager")
}

pub fn images_dir() -> PathBuf {
    data_dir().join("images")
}

fn history_path() -> PathBuf {
    data_dir().join("history.json")
}

fn settings_path() -> PathBuf {
    data_dir().join("settings.json")
}

/// 确保数据目录与图片目录存在。
pub fn ensure_dirs() {
    let _ = fs::create_dir_all(data_dir());
    let _ = fs::create_dir_all(images_dir());
}

/// 加载历史，自动迁移旧版纯文本格式。
pub fn load_entries() -> Vec<ClipEntry> {
    let raw = match fs::read_to_string(history_path()) {
        Ok(s) => s,
        Err(_) => return Vec::new(),
    };

    // 优先按新版格式解析
    if let Ok(entries) = serde_json::from_str::<Vec<ClipEntry>>(&raw) {
        return entries;
    }

    // 回退：迁移旧版纯文本格式
    if let Ok(legacy) = serde_json::from_str::<Vec<LegacyEntry>>(&raw) {
        let migrated: Vec<ClipEntry> = legacy
            .into_iter()
            .map(|e| ClipEntry {
                id: e.id,
                content: crate::model::ClipContent::Text { text: e.content },
                created_at: e.created_at,
                pinned: e.pinned,
            })
            .collect();
        // 迁移后立即用新格式写回
        save_entries(&migrated);
        return migrated;
    }

    Vec::new()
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

/// 删除图片文件（忽略不存在）。
pub fn delete_image_files(files: &[PathBuf]) {
    for path in files {
        if path.exists() {
            let _ = fs::remove_file(path);
        }
    }
}

/// 启动后台保存线程：防抖合并，避免频繁磁盘 IO。
pub fn spawn_saver() -> SaveTx {
    let (tx, rx) = mpsc::channel::<SaveCommand>();
    std::thread::spawn(move || {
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
                    flush(&mut pending_entries, &mut pending_settings);
                    break;
                }
            }
            while let Ok(cmd) = rx.recv_timeout(Duration::from_millis(180)) {
                match cmd {
                    SaveCommand::Entries(e) => pending_entries = Some(e),
                    SaveCommand::Settings(s) => pending_settings = Some(s),
                }
            }
            flush(&mut pending_entries, &mut pending_settings);
        }
    });
    tx
}

fn flush(entries: &mut Option<Vec<ClipEntry>>, settings: &mut Option<Settings>) {
    if let Some(e) = entries.take() {
        save_entries(&e);
    }
    if let Some(s) = settings.take() {
        save_settings(&s);
    }
}
