use chrono::{DateTime, Local, Utc};
use serde::{Deserialize, Serialize};
use std::time::{Duration, Instant};

/// 单条文本最多保留的字节数（防止超大文本占用内存）。
pub const MAX_TEXT_BYTES: usize = 128 * 1024;
/// 图片像素上限，超过则跳过（防止超大图片爆内存）。
pub const MAX_IMAGE_PIXELS: u32 = 32_000_000;
/// 缩略图最长边。
pub const THUMB_MAX_EDGE: u32 = 160;

/// 一条剪贴板历史的内容。
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ClipContent {
    /// 纯文本，直接保存在元数据中。
    Text { text: String },
    /// 图片，内容以 PNG 文件保存在 images 目录，元数据只存引用。
    Image {
        /// PNG 文件名（相对 images 目录）
        file: String,
        /// 缩略图文件名
        thumb: String,
        width: u32,
        height: u32,
        /// 文件字节数
        bytes: u64,
    },
}

/// 历史条目（文本与图片统一结构，便于序列化与过滤）。
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ClipEntry {
    pub id: u64,
    pub content: ClipContent,
    pub created_at: i64,
    pub pinned: bool,
}

impl ClipEntry {
    pub fn new_text(id: u64, text: String) -> Self {
        Self {
            id,
            content: ClipContent::Text { text },
            created_at: Utc::now().timestamp_millis(),
            pinned: false,
        }
    }

    pub fn new_image(id: u64, file: String, thumb: String, width: u32, height: u32, bytes: u64) -> Self {
        Self {
            id,
            content: ClipContent::Image { file, thumb, width, height, bytes },
            created_at: Utc::now().timestamp_millis(),
            pinned: false,
        }
    }

    pub fn is_image(&self) -> bool {
        matches!(self.content, ClipContent::Image { .. })
    }

    /// 本地时间，例如 "12-03 00:15:22"。
    pub fn time_string(&self) -> String {
        DateTime::from_timestamp_millis(self.created_at)
            .map(|dt| dt.with_timezone(&Local).format("%m-%d %H:%M:%S").to_string())
            .unwrap_or_default()
    }

    /// 供搜索匹配的小写文本（文本取内容，图片取尺寸描述）。
    pub fn search_text(&self) -> String {
        match &self.content {
            ClipContent::Text { text } => text.to_lowercase(),
            ClipContent::Image { width, height, .. } => format!("图片 image {}x{}", width, height),
        }
    }

    /// 列表单行摘要。
    pub fn preview(&self) -> String {
        match &self.content {
            ClipContent::Text { text } => {
                let line = text.lines().next().unwrap_or("").trim();
                let mut out = String::with_capacity(line.len().min(128));
                for (i, ch) in line.chars().enumerate() {
                    if i >= 120 {
                        out.push('…');
                        break;
                    }
                    out.push(ch);
                }
                out
            }
            ClipContent::Image { width, height, bytes, .. } => {
                format!("图片 {}×{}  {:.1} KB", width, height, *bytes as f64 / 1024.0)
            }
        }
    }
}

/// 旧版本历史条目（纯文本），用于迁移。
#[derive(Deserialize)]
pub struct LegacyEntry {
    pub id: u64,
    pub content: String,
    pub created_at: i64,
    pub pinned: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Settings {
    pub max_entries: usize,
    pub listen_enabled: bool,
    pub hotkey_enabled: bool,
    pub launch_on_startup: bool,
    /// 保存图片历史
    pub capture_images: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            max_entries: 200,
            listen_enabled: true,
            hotkey_enabled: true,
            launch_on_startup: false,
            capture_images: true,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Filter {
    All,
    Text,
    Image,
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
