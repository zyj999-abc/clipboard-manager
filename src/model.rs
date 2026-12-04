//! 数据模型：条目内容、预计算的行级缓存、设置与裁剪策略。
//!
//! 关键设计：列表渲染所需的全部派生数据（时间字符串、摘要、搜索键、缩略图引用）
//! 都预先算好放进 [`EntryCache`]，并以 `Arc` 共享。UI 每帧只做指针复制，
//! 不再重复做字符串分配与时间格式化。

use chrono::{DateTime, Local, Utc};
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// 单条文本最多保留的字节数（超出部分截断而非丢弃）。
pub const MAX_TEXT_BYTES: usize = 128 * 1024;
/// 图片像素上限，超过则跳过（防止超大图片爆内存）。
pub const MAX_IMAGE_PIXELS: u32 = 32_000_000;
/// 缩略图最长边。
pub const THUMB_MAX_EDGE: u32 = 160;
/// 预览图最长边：原图降采样到此尺寸后再上传纹理，控制显存与解码耗时。
pub const PREVIEW_MAX_EDGE: u32 = 2048;
/// 所有文本条目的总字节上限，超出时从最旧的非固定条目开始裁剪。
pub const MAX_TOTAL_TEXT_BYTES: usize = 24 * 1024 * 1024;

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

/// 条目的派生数据缓存：只在条目创建、内容编辑或反序列化后计算一次。
#[derive(Clone, Debug, Default)]
pub struct EntryCache {
    /// 本地时间字符串，例如 "12-03 00:15:22"
    pub time: String,
    /// 列表首行摘要（已截断到 120 字符）
    pub preview: String,
    /// 次要信息：文本为"行数 · 字符数"，图片为文件大小
    pub detail: String,
    /// 图片搜索键；文本条目为空（文本直接搜原文，避免为小写副本再占一份内存）
    pub image_key: String,
    /// 缩略图文件名（共享引用，行数据克隆零分配）
    pub thumb: Option<Arc<str>>,
}

/// 历史条目（文本与图片统一结构，便于序列化与过滤）。
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ClipEntry {
    pub id: u64,
    pub content: ClipContent,
    pub created_at: i64,
    pub pinned: bool,
    /// 运行时缓存，不参与序列化；反序列化后需调用 [`ClipEntry::refresh_cache`]。
    #[serde(skip)]
    pub cache: Arc<EntryCache>,
}

impl ClipEntry {
    pub fn new_text(id: u64, text: String) -> Self {
        let mut entry = Self {
            id,
            content: ClipContent::Text { text },
            created_at: Utc::now().timestamp_millis(),
            pinned: false,
            cache: Arc::new(EntryCache::default()),
        };
        entry.refresh_cache();
        entry
    }

    pub fn new_image(
        id: u64,
        file: String,
        thumb: String,
        width: u32,
        height: u32,
        bytes: u64,
    ) -> Self {
        let mut entry = Self {
            id,
            content: ClipContent::Image { file, thumb, width, height, bytes },
            created_at: Utc::now().timestamp_millis(),
            pinned: false,
            cache: Arc::new(EntryCache::default()),
        };
        entry.refresh_cache();
        entry
    }

    /// 由旧版纯文本条目迁移而来。
    pub fn from_legacy(id: u64, text: String, created_at: i64, pinned: bool) -> Self {
        let mut entry = Self {
            id,
            content: ClipContent::Text { text },
            created_at,
            pinned,
            cache: Arc::new(EntryCache::default()),
        };
        entry.refresh_cache();
        entry
    }

    /// 重新计算派生缓存。内容或创建时间变化后必须调用。
    pub fn refresh_cache(&mut self) {
        self.cache = Arc::new(build_cache(&self.content, self.created_at));
    }

    pub fn is_image(&self) -> bool {
        matches!(self.content, ClipContent::Image { .. })
    }

    pub fn text(&self) -> Option<&str> {
        match &self.content {
            ClipContent::Text { text } => Some(text.as_str()),
            ClipContent::Image { .. } => None,
        }
    }

    /// 参与搜索匹配的原文：文本条目为文本本身，图片条目为预计算的尺寸键。
    pub fn search_haystack(&self) -> &str {
        match &self.content {
            ClipContent::Text { text } => text.as_str(),
            ClipContent::Image { .. } => self.cache.image_key.as_str(),
        }
    }

    /// 该条目占用的文本字节数（图片不计入，图片体积在磁盘上）。
    pub fn text_len(&self) -> usize {
        match &self.content {
            ClipContent::Text { text } => text.len(),
            ClipContent::Image { .. } => 0,
        }
    }
}

/// 按内容与时间构造派生缓存。
fn build_cache(content: &ClipContent, created_at: i64) -> EntryCache {
    let time = DateTime::from_timestamp_millis(created_at)
        .map(|dt| dt.with_timezone(&Local).format("%m-%d %H:%M:%S").to_string())
        .unwrap_or_default();

    match content {
        ClipContent::Text { text } => {
            // 取第一个非空行作为摘要，避免多行文本首行为空时列表显示空白
            let line = text
                .lines()
                .find(|l| !l.trim().is_empty())
                .unwrap_or("")
                .trim();
            let mut preview = String::with_capacity(line.len().min(128) + 3);
            for (i, ch) in line.chars().enumerate() {
                if i >= 120 {
                    preview.push('…');
                    break;
                }
                preview.push(ch);
            }
            let lines = text.lines().count();
            let chars = text.chars().count();
            let detail = if lines > 1 {
                format!("{lines} 行 · {chars} 字符")
            } else {
                format!("{chars} 字符")
            };
            EntryCache {
                time,
                preview,
                detail,
                image_key: String::new(),
                thumb: None,
            }
        }
        ClipContent::Image { thumb, width, height, bytes, .. } => EntryCache {
            time,
            preview: format!("图片 {width}×{height}"),
            detail: format!("{:.1} KB", *bytes as f64 / 1024.0),
            // 同时提供中英文与裸尺寸，方便用 "1920x1080" 或 "图片" 检索
            image_key: format!("图片 image {width}x{height} {width} {height}"),
            thumb: Some(Arc::from(thumb.as_str())),
        },
    }
}

/// 大小写不敏感的子串匹配。
///
/// 常见情形（查询词为纯 ASCII）走零分配字节扫描；只有查询含非 ASCII 字符时才
/// 回退到 `to_lowercase`，从而在保持 Unicode 折叠正确性的同时避免为每条历史
/// 额外保存一份小写副本。
pub fn matches_query(haystack: &str, needle_lower: &str) -> bool {
    if needle_lower.is_empty() {
        return true;
    }
    if needle_lower.is_ascii() {
        contains_ignore_ascii_case(haystack, needle_lower)
    } else {
        haystack.to_lowercase().contains(needle_lower)
    }
}

/// 零分配的 ASCII 大小写不敏感子串查找。`needle` 必须已是小写。
fn contains_ignore_ascii_case(haystack: &str, needle: &str) -> bool {
    let hb = haystack.as_bytes();
    let nb = needle.as_bytes();
    if nb.is_empty() {
        return true;
    }
    if nb.len() > hb.len() {
        return false;
    }
    let last = hb.len() - nb.len();
    let first = nb[0];
    let mut i = 0;
    while i <= last {
        if hb[i].to_ascii_lowercase() == first {
            let mut j = 1;
            while j < nb.len() && hb[i + j].to_ascii_lowercase() == nb[j] {
                j += 1;
            }
            if j == nb.len() {
                return true;
            }
        }
        i += 1;
    }
    false
}

/// 把超长文本截断到 [`MAX_TEXT_BYTES`]（按字符边界），返回是否发生了截断。
///
/// 之前的实现是直接丢弃超长文本，用户复制大段日志后会发现"什么都没记下来"，
/// 这里改为保留前 128KB 并明确提示。
pub fn truncate_text(text: String) -> (String, bool) {
    if text.len() <= MAX_TEXT_BYTES {
        return (text, false);
    }
    let mut end = MAX_TEXT_BYTES;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    let mut out = String::with_capacity(end + 3);
    out.push_str(&text[..end]);
    out.push('…');
    (out, true)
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
#[serde(default)]
pub struct Settings {
    pub max_entries: usize,
    pub listen_enabled: bool,
    pub hotkey_enabled: bool,
    pub launch_on_startup: bool,
    /// 保存图片历史
    pub capture_images: bool,
    /// 点击条目复制后自动隐藏窗口
    pub hide_on_copy: bool,
    /// 复制后把内容直接粘贴到上一个活动窗口
    pub paste_after_copy: bool,
    /// 清空历史前需要二次确认
    pub confirm_clear: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            max_entries: 200,
            listen_enabled: true,
            hotkey_enabled: true,
            launch_on_startup: false,
            capture_images: true,
            hide_on_copy: true,
            paste_after_copy: false,
            confirm_clear: true,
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
            until: Instant::now() + Duration::from_millis(1800),
        }
    }
}

/// 按条数上限与文本总字节上限裁剪历史：优先保留被固定的条目。
///
/// `entries[0]` 是最新条目，因此裁剪必须从尾部（最旧）开始。返回被移除的图片条目
/// 对应的 (原图文件名, 缩略图文件名)，供调用方清理磁盘上的文件。
pub fn trim_entries(entries: &mut Vec<ClipEntry>, max: usize) -> Vec<(String, String)> {
    let mut removed: Vec<(String, String)> = Vec::new();

    // 1) 条数上限：从最旧的非固定条目开始移除，直到数量达标。
    //    若全部都是固定条目则不再删除——固定内容不应因上限变小而丢失。
    let mut i = entries.len();
    while i > 0 && entries.len() > max {
        i -= 1;
        if !entries[i].pinned {
            if let ClipContent::Image { file, thumb, .. } = &entries[i].content {
                removed.push((file.clone(), thumb.clone()));
            }
            entries.remove(i);
        }
    }

    // 2) 文本总字节上限：同样从最旧的非固定条目开始移除
    let mut total: usize = entries.iter().map(ClipEntry::text_len).sum();
    let mut i = entries.len();
    while i > 0 && total > MAX_TOTAL_TEXT_BYTES {
        i -= 1;
        if !entries[i].pinned {
            total -= entries[i].text_len();
            if let ClipContent::Image { file, thumb, .. } = &entries[i].content {
                removed.push((file.clone(), thumb.clone()));
            }
            entries.remove(i);
        }
    }

    removed
}
