//! 持久化：目录定位、历史读写（含旧格式迁移）、原子写入、日志与防抖保存线程。

use crate::event::{SaveCommand, SaveTx};
use crate::model::{ClipEntry, LegacyEntry, Settings};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::PathBuf;
use std::sync::{mpsc, Arc, OnceLock};
use std::time::{Duration, Instant};

/// 数据目录只解析一次，避免每次读写都查询环境变量。
static DATA_DIR: OnceLock<PathBuf> = OnceLock::new();
/// 日志文件超过此大小后轮转为 .old，避免无限增长。
const LOG_MAX_BYTES: u64 = 512 * 1024;

pub fn data_dir() -> PathBuf {
    DATA_DIR
        .get_or_init(|| {
            dirs::data_dir()
                .unwrap_or_else(|| dirs::home_dir().unwrap_or_else(|| PathBuf::from(".")))
                .join("clipboard-manager")
        })
        .clone()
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

/// 追加一行日志到数据目录（Windows 下没有控制台，文件日志是唯一的诊断手段）。
pub fn log(message: &str) {
    let path = data_dir().join("clipboard-manager.log");
    if let Ok(meta) = fs::metadata(&path) {
        if meta.len() > LOG_MAX_BYTES {
            let _ = fs::rename(&path, path.with_extension("log.old"));
        }
    }
    if let Ok(mut file) = OpenOptions::new().create(true).append(true).open(&path) {
        let stamp = chrono::Local::now().format("%Y-%m-%d %H:%M:%S");
        let _ = writeln!(file, "[{stamp}] {message}");
    }
}

/// 安装 panic 钩子：把崩溃位置与原因写入日志后再走默认处理。
pub fn install_panic_hook() {
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let location = info
            .location()
            .map(|l| format!("{}:{}", l.file(), l.line()))
            .unwrap_or_else(|| "未知位置".into());
        let payload = info
            .payload()
            .downcast_ref::<&str>()
            .map(|s| (*s).to_string())
            .or_else(|| info.payload().downcast_ref::<String>().cloned())
            .unwrap_or_else(|| "未知 panic".into());
        log(&format!("PANIC at {location}: {payload}"));
        previous(info);
    }));
}

/// 加载历史，自动迁移旧版纯文本格式，并重建派生缓存。
///
/// 返回 `(条目, 是否解析成功)`。解析失败时调用方必须跳过"清理孤立图片"，
/// 否则会把 images 目录里所有图片误判为孤儿而删除。
pub fn load_entries() -> (Vec<ClipEntry>, bool) {
    let raw = match fs::read_to_string(history_path()) {
        Ok(s) => s,
        Err(_) => return (Vec::new(), true),
    };

    // 优先按新版格式解析
    if let Ok(mut entries) = serde_json::from_str::<Vec<ClipEntry>>(&raw) {
        for entry in &mut entries {
            entry.refresh_cache();
        }
        return (entries, true);
    }

    // 回退：迁移旧版纯文本格式
    if let Ok(legacy) = serde_json::from_str::<Vec<LegacyEntry>>(&raw) {
        let migrated: Vec<ClipEntry> = legacy
            .into_iter()
            .map(|e| ClipEntry::from_legacy(e.id, e.content, e.created_at, e.pinned))
            .collect();
        log(&format!("已迁移旧版历史 {} 条", migrated.len()));
        // 迁移后立即用新格式写回
        save_entries(&migrated);
        return (migrated, true);
    }

    log("history.json 无法解析，已按空历史启动（保留原文件与图片，等待人工处理）");
    (Vec::new(), false)
}

pub fn load_settings() -> Settings {
    let mut settings = fs::read_to_string(settings_path())
        .ok()
        .and_then(|s| serde_json::from_str::<Settings>(&s).ok())
        .unwrap_or_default();
    // 手工编辑配置文件可能写入越界值，这里统一夹到合理区间
    settings.max_entries = settings.max_entries.clamp(10, 5000);
    settings
}

/// 原子写文件：先写临时文件再改名，避免写到一半时崩溃导致文件损坏。
///
/// 临时文件名带进程号与递增序号：退出时主线程会同步落盘一次，与保存线程并发
/// 写同一个临时文件会互相截断，必须错开。
fn write_atomic(path: &PathBuf, json: &str) {
    static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let unique = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let tmp = path.with_extension(format!("json.{}.{}.tmp", std::process::id(), unique));
    match fs::write(&tmp, json) {
        Ok(()) => {
            if fs::rename(&tmp, path).is_err() {
                let _ = fs::remove_file(&tmp);
                log(&format!("写入 {} 失败（改名失败）", path.display()));
            }
        }
        Err(e) => {
            let _ = fs::remove_file(&tmp);
            log(&format!("写入 {} 失败: {e}", path.display()));
        }
    }
}

/// 保存历史。使用紧凑 JSON：比 pretty 体积小约三成，序列化与写盘都更快。
pub fn save_entries(entries: &[ClipEntry]) {
    match serde_json::to_string(entries) {
        Ok(json) => write_atomic(&history_path(), &json),
        Err(e) => log(&format!("序列化历史失败: {e}")),
    }
}

pub fn save_settings(settings: &Settings) {
    match serde_json::to_string(settings) {
        Ok(json) => write_atomic(&settings_path(), &json),
        Err(e) => log(&format!("序列化设置失败: {e}")),
    }
}

/// 删除图片文件（忽略不存在）。
pub fn delete_image_files(files: &[PathBuf]) {
    for path in files {
        let _ = fs::remove_file(path);
    }
}

/// 启动后台保存线程。
///
/// 策略：空闲时**阻塞在 `recv()` 上，零唤醒**；收到第一条命令后进入防抖窗口，
/// 窗口内静默 180ms 即落盘，同时用 1.5s 的最大延迟兜底——持续高频复制时也
/// 保证数据最多延迟 1.5s 落盘，不会被无限推迟。
pub fn spawn_saver() -> SaveTx {
    let (tx, rx) = mpsc::channel::<SaveCommand>();
    std::thread::spawn(move || {
        const DEBOUNCE: Duration = Duration::from_millis(180);
        const MAX_DELAY: Duration = Duration::from_millis(1500);

        loop {
            let first = match rx.recv() {
                Ok(cmd) => cmd,
                Err(_) => break,
            };
            let mut pending_entries: Option<Arc<Vec<ClipEntry>>> = None;
            let mut pending_settings: Option<Settings> = None;
            apply(first, &mut pending_entries, &mut pending_settings);

            let deadline = Instant::now() + MAX_DELAY;
            loop {
                let now = Instant::now();
                if now >= deadline {
                    break;
                }
                let wait = DEBOUNCE.min(deadline - now);
                match rx.recv_timeout(wait) {
                    Ok(cmd) => apply(cmd, &mut pending_entries, &mut pending_settings),
                    Err(mpsc::RecvTimeoutError::Timeout) => break,
                    Err(mpsc::RecvTimeoutError::Disconnected) => {
                        flush(&mut pending_entries, &mut pending_settings);
                        return;
                    }
                }
            }
            flush(&mut pending_entries, &mut pending_settings);
        }
    });
    tx
}

fn apply(
    cmd: SaveCommand,
    entries: &mut Option<Arc<Vec<ClipEntry>>>,
    settings: &mut Option<Settings>,
) {
    match cmd {
        SaveCommand::Entries(e) => *entries = Some(e),
        SaveCommand::Settings(s) => *settings = Some(s),
    }
}

fn flush(entries: &mut Option<Arc<Vec<ClipEntry>>>, settings: &mut Option<Settings>) {
    if let Some(e) = entries.take() {
        save_entries(&e);
    }
    if let Some(s) = settings.take() {
        save_settings(&s);
    }
}
