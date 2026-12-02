use chrono::{DateTime, Local, Utc};
use serde::{Deserialize, Serialize};
use std::time::{Duration, Instant};

/// 单条文本最多保留的字节数，防止超大内容撑爆内存。
pub const MAX_ENTRY_BYTES: usize = 64 * 1024;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ClipEntry {
    pub id: u64,
    pub content: String,
    /// Unix 时间戳（毫秒）
    pub created_at: i64,
    pub pinned: bool,
}

impl ClipEntry {
    pub fn new(id: u64, content: String) -> Self {
        Self {
            id,
            content,
            created_at: Utc::now().timestamp_millis(),
            pinned: false,
        }
    }

    /// 本地时间，例如 "12-03 00:15:22"。
    pub fn time_string(&self) -> String {
        DateTime::from_timestamp_millis(self.created_at)
            .map(|dt| dt.with_timezone(&Local).format("%m-%d %H:%M:%S").to_string())
            .unwrap_or_default()
    }

    /// 列表单行摘要，最多 120 个字符（不按字节截断，避免中文乱码）。
    pub fn preview(&self) -> String {
        let line = self.content.lines().next().unwrap_or("").trim();
        let mut out: String = String::with_capacity(line.len().min(128));
        for (i, ch) in line.chars().enumerate() {
            if i >= 120 {
                out.push('…');
                break;
            }
            out.push(ch);
        }
        out
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Settings {
    pub max_entries: usize,
    pub listen_enabled: bool,
    pub hotkey_enabled: bool,
    pub launch_on_startup: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            max_entries: 200,
            listen_enabled: true,
            hotkey_enabled: true,
            launch_on_startup: false,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Filter {
    All,
    Pinned,
}

pub struct Toast {
    pub text: String,
    pub until: Instant,
}

impl Toast {
    pub fn new(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            until: Instant::now() + Duration::from_secs(2),
        }
    }
}

/// 按上限裁剪历史：优先保留被固定的条目。
pub fn trim_entries(entries: &mut Vec<ClipEntry>, max: usize) {
    let over = entries.len().saturating_sub(max);
    if over == 0 {
        return;
    }
    let mut removed = 0usize;
    entries.retain(|entry| {
        if entry.pinned {
            true
        } else if removed < over {
            removed += 1;
            false
        } else {
            true
        }
    });
    if entries.len() > max {
        entries.truncate(max);
    }
}
