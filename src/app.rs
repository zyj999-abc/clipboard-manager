//! 主线程：独占权威状态，虚拟滚动列表 + 行级缓存，键盘导航，文本查看与编辑。
//!
//! 性能要点：
//! - 列表使用 `show_rows` 虚拟滚动，每帧只为可见行创建控件；
//! - 行渲染所需的字符串全部来自 [`EntryCache`]，每帧零分配；
//! - 缩略图纹理在滚动闭包内按需加载，LRU 限量，不整表克隆；
//! - 统计信息、过滤结果、行数据都只在状态变化时重算。

use crate::event::{AppEvent, EventRx, IoCommand, IoTx, SaveCommand, SaveTx, TrayCommand, TrayTx};
use crate::model::{
    matches_query, trim_entries, truncate_text, ClipContent, ClipEntry, EntryCache, Filter,
    Settings, Toast,
};
use eframe::egui;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// 缩略图纹理 LRU 容量。
const MAX_CACHED_TEXTURES: usize = 60;
/// 单行内部可用高度（缩略图按此高度显示）。
const ROW_INNER_H: f32 = 46.0;
const ROW_PAD_X: f32 = 8.0;
const ROW_PAD_Y: f32 = 7.0;
/// 单行总高度。虚拟滚动要求行高固定，因此用精确尺寸分配保证一致。
const ROW_H: f32 = ROW_INNER_H + ROW_PAD_Y * 2.0;
/// 列表下方为设置面板与提示条预留的高度。
const FOOTER_RESERVE: f32 = 128.0;
/// 两次落盘之间的最小间隔：连续复制时合并为一次写盘。
const SAVE_INTERVAL: Duration = Duration::from_millis(200);
const SEARCH_ID: &str = "clipboard_search_input";
const DIGIT_KEYS: [egui::Key; 9] = [
    egui::Key::Num1,
    egui::Key::Num2,
    egui::Key::Num3,
    egui::Key::Num4,
    egui::Key::Num5,
    egui::Key::Num6,
    egui::Key::Num7,
    egui::Key::Num8,
    egui::Key::Num9,
];

#[derive(Debug)]
enum Action {
    Copy(u64),
    TogglePin(u64),
    Remove(u64),
    Preview(u64),
    Edit(u64),
    Clear,
}

struct TextureEntry {
    handle: egui::TextureHandle,
    used_at: u64,
}

/// 复制操作要写回剪贴板的内容。
enum CopyPayload {
    Text(String),
    Image(PathBuf),
}

/// 一行的渲染数据：全部字段都是共享引用或标量，克隆零分配。
struct RowData {
    id: u64,
    is_image: bool,
    pinned: bool,
    cache: Arc<EntryCache>,
}

struct Stats {
    total: usize,
    images: usize,
    size: String,
}

pub struct App {
    event_rx: EventRx,
    save_tx: SaveTx,
    io_tx: IoTx,
    tray_tx: TrayTx,
    visible: Arc<AtomicBool>,
    data_dir: PathBuf,

    /// 历史数据。用 `Arc` 与保存线程共享：落盘时只复制指针。
    entries: Arc<Vec<ClipEntry>>,
    settings: Settings,
    next_id: u64,

    query: String,
    filter: Filter,
    /// 过滤结果（entries 下标）、行渲染数据、统计信息：仅在状态变化时重建
    filtered: Vec<usize>,
    rows: Vec<RowData>,
    stats: Stats,
    dirty: bool,

    entries_dirty: bool,
    last_save: Instant,

    /// 键盘选中行的条目 id（下标会随新条目插入而漂移，因此以 id 为准）
    selected_id: Option<u64>,
    /// 由 selected_id 在 rebuild 后解析出的行下标
    selected: Option<usize>,
    scroll_to_selected: bool,
    /// 已同步到托盘线程的热键开关状态，避免重复投递命令
    hotkey_applied: bool,
    /// 设置面板上一帧的实际高度，用于给列表留出正确的底部空间
    settings_height: f32,
    /// 上一帧主窗口是否拥有焦点，用于在失去焦点时记录"上一个窗口"
    was_focused: bool,
    first_frame: bool,

    /// 缩略图纹理 LRU 缓存：缩略图文件名 → 纹理与最近使用序号
    textures: HashMap<Arc<str>, TextureEntry>,
    texture_clock: u64,

    /// 图片预览（纹理由 I/O 线程解码后回传）
    preview_id: Option<u64>,
    preview_tex: Option<egui::TextureHandle>,
    preview_loading: bool,
    preview_open: bool,

    /// 文本查看 / 编辑
    edit_id: Option<u64>,
    edit_buf: String,
    edit_open: bool,

    /// 清空二次确认的截止时间
    clear_confirm_until: Option<Instant>,
    toast: Option<Toast>,
}

impl App {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        event_rx: EventRx,
        save_tx: SaveTx,
        io_tx: IoTx,
        tray_tx: TrayTx,
        visible: Arc<AtomicBool>,
        data_dir: PathBuf,
        entries: Vec<ClipEntry>,
        settings: Settings,
        next_id: u64,
        history_ok: bool,
    ) -> Self {
        let hotkey_applied = settings.hotkey_enabled;
        let mut app = Self {
            event_rx,
            save_tx,
            io_tx,
            tray_tx,
            visible,
            data_dir,
            entries: Arc::new(entries),
            settings,
            next_id,
            query: String::new(),
            filter: Filter::All,
            filtered: Vec::new(),
            rows: Vec::new(),
            stats: Stats { total: 0, images: 0, size: String::new() },
            dirty: true,
            entries_dirty: false,
            last_save: Instant::now(),
            selected_id: None,
            selected: None,
            scroll_to_selected: false,
            hotkey_applied,
            settings_height: 26.0,
            was_focused: true,
            first_frame: true,
            textures: HashMap::new(),
            texture_clock: 0,
            preview_id: None,
            preview_tex: None,
            preview_loading: false,
            preview_open: false,
            edit_id: None,
            edit_buf: String::new(),
            edit_open: false,
            clear_confirm_until: None,
            toast: None,
        };
        app.rebuild();
        // history.json 解析失败时不能清理"孤立"图片：此时引用集合为空，
        // 会把 images 目录里的全部图片误删。
        if history_ok {
            app.prune_orphan_images();
        }
        app
    }

    fn entries_mut(&mut self) -> &mut Vec<ClipEntry> {
        Arc::make_mut(&mut self.entries)
    }

    fn notify(&mut self, text: impl Into<String>) {
        self.toast = Some(Toast::new(text));
    }

    fn image_paths(&self) -> Vec<PathBuf> {
        let dir = self.data_dir.join("images");
        match std::fs::read_dir(&dir) {
            Ok(rd) => rd.flatten().map(|e| e.path()).collect(),
            Err(_) => Vec::new(),
        }
    }

    /// 启动时清理不再被任何历史条目引用的图片文件。
    fn prune_orphan_images(&mut self) {
        let mut referenced = std::collections::HashSet::new();
        for entry in self.entries.iter() {
            if let ClipContent::Image { file, thumb, .. } = &entry.content {
                referenced.insert(file.as_str());
                referenced.insert(thumb.as_str());
            }
        }
        let orphaned: Vec<PathBuf> = self
            .image_paths()
            .into_iter()
            .filter(|p| {
                p.file_name()
                    .and_then(|n| n.to_str())
                    .map(|n| !referenced.contains(n))
                    .unwrap_or(false)
            })
            .collect();
        if !orphaned.is_empty() {
            crate::storage::log(&format!("清理孤立图片文件 {} 个", orphaned.len()));
            let _ = self.io_tx.send(IoCommand::DeleteFiles(orphaned));
        }
    }

    /// 重建过滤结果、行数据与统计信息。仅在状态变化时调用。
    fn rebuild(&mut self) {
        let needle = self.query.trim().to_lowercase();
        self.filtered.clear();
        for (i, entry) in self.entries.iter().enumerate() {
            let by_filter = match self.filter {
                Filter::All => true,
                Filter::Text => !entry.is_image(),
                Filter::Image => entry.is_image(),
                Filter::Pinned => entry.pinned,
            };
            if by_filter && matches_query(entry.search_haystack(), &needle) {
                self.filtered.push(i);
            }
        }

        self.rows.clear();
        self.rows.reserve(self.filtered.len());
        for &i in &self.filtered {
            let entry = &self.entries[i];
            self.rows.push(RowData {
                id: entry.id,
                is_image: entry.is_image(),
                pinned: entry.pinned,
                cache: entry.cache.clone(),
            });
        }

        self.stats = compute_stats(&self.entries);
        // 下标会随新条目插入而整体漂移，重新按 id 定位选中行
        self.selected = self
            .selected_id
            .and_then(|id| self.rows.iter().position(|r| r.id == id));
        self.dirty = false;
    }

    /// 把被裁剪掉的图片文件交给 I/O 线程删除。
    fn delete_removed_images(&self, removed: Vec<(String, String)>) {
        if removed.is_empty() {
            return;
        }
        let dir = self.data_dir.join("images");
        let files: Vec<PathBuf> = removed
            .into_iter()
            .flat_map(|(file, thumb)| [dir.join(file), dir.join(thumb)])
            .collect();
        let _ = self.io_tx.send(IoCommand::DeleteFiles(files));
    }

    fn quit(&mut self) -> ! {
        // 退出前同步落盘一次，避免防抖窗口内的改动丢失
        crate::storage::save_entries(self.entries.as_slice());
        crate::storage::save_settings(&self.settings);
        crate::storage::log("退出");
        let _ = self.io_tx.send(IoCommand::Shutdown);
        #[cfg(windows)]
        {
            crate::tray::request_tray_cleanup();
            std::thread::sleep(Duration::from_millis(100));
        }
        std::process::exit(0)
    }

    fn handle_events(&mut self, ctx: &egui::Context) {
        while let Ok(event) = self.event_rx.try_recv() {
            match event {
                AppEvent::NewText { text, truncated } => {
                    // 去重由 I/O 线程的基线负责（用原文比较），这里不再二次去重：
                    // 截断后的文本可能与另一条超长文本相同，误判会漏记。
                    let id = self.next_id;
                    self.next_id += 1;
                    let max = self.settings.max_entries;
                    let entry = ClipEntry::new_text(id, text);
                    let entries = self.entries_mut();
                    entries.insert(0, entry);
                    let removed = trim_entries(entries, max);
                    self.delete_removed_images(removed);
                    self.entries_dirty = true;
                    self.dirty = true;
                    if truncated {
                        self.notify("文本超过 128KB，已截断保留前半部分");
                    }
                }
                AppEvent::NewImage { file, thumb, width, height, bytes } => {
                    // 图片按内容 hash 命名，同一图片天然共享文件。若历史中已有相同文件，
                    // 先移除旧条目再把新条目放到顶部，避免多条目共享文件导致删除时误删。
                    let id = self.next_id;
                    self.next_id += 1;
                    let max = self.settings.max_entries;
                    let entry =
                        ClipEntry::new_image(id, file.clone(), thumb, width, height, bytes);
                    let entries = self.entries_mut();
                    entries.retain(|e| match &e.content {
                        ClipContent::Image { file: f, .. } => f != &file,
                        _ => true,
                    });
                    entries.insert(0, entry);
                    let removed = trim_entries(entries, max);
                    self.delete_removed_images(removed);
                    self.entries_dirty = true;
                    self.dirty = true;
                }
                AppEvent::PreviewReady { id, width, height, rgba } => {
                    if self.preview_open && self.preview_id == Some(id) {
                        let color = egui::ColorImage::from_rgba_unmultiplied(
                            [width as usize, height as usize],
                            &rgba,
                        );
                        self.preview_tex = Some(ctx.load_texture(
                            format!("preview_{id}"),
                            color,
                            egui::TextureOptions::LINEAR,
                        ));
                        self.preview_loading = false;
                    }
                }
                AppEvent::PreviewFailed { id } => {
                    if self.preview_id == Some(id) {
                        self.preview_loading = false;
                        self.preview_tex = None;
                    }
                }
                AppEvent::ClearHistory => {
                    // 托盘菜单同样走二次确认：误点一次就永久删掉全部历史与图片，
                    // 且不可撤销，代价太高。
                    if self.settings.confirm_clear {
                        self.clear_confirm_until =
                            Some(Instant::now() + Duration::from_secs(5));
                        self.notify("3 秒内再次点击「清空」确认删除全部历史");
                        #[cfg(windows)]
                        crate::tray::show_window();
                    } else {
                        self.clear_all();
                        self.notify("历史已清空");
                    }
                }
                AppEvent::Notify(text) => {
                    self.notify(text);
                }
                AppEvent::Quit => self.quit(),
            }
        }
    }

    fn clear_all(&mut self) {
        // 只删除当前历史引用到的文件，不扫目录：I/O 线程可能刚写完一张新图片
        // 并已发出 NewImage，扫目录会把那个尚未入列的文件一起删掉。
        let dir = self.data_dir.join("images");
        let files: Vec<PathBuf> = self
            .entries
            .iter()
            .filter_map(|e| match &e.content {
                ClipContent::Image { file, thumb, .. } => {
                    Some([dir.join(file), dir.join(thumb)])
                }
                _ => None,
            })
            .flatten()
            .collect();
        self.entries_mut().clear();
        self.textures.clear();
        self.preview_tex = None;
        self.preview_open = false;
        self.preview_id = None;
        self.edit_open = false;
        self.edit_id = None;
        self.edit_buf.clear();
        self.selected = None;
        self.selected_id = None;
        self.clear_confirm_until = None;
        self.entries_dirty = true;
        self.dirty = true;
        if !files.is_empty() {
            let _ = self.io_tx.send(IoCommand::DeleteFiles(files));
        }
        // 重置去重基线：否则清空后再次复制同一条内容不会被记录
        let _ = self.io_tx.send(IoCommand::ResetBaseline);
    }

    fn hide_window(&mut self, ctx: &egui::Context) {
        self.visible.store(false, Ordering::Relaxed);
        ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false));
    }

    /// 处理键盘导航。返回是否需要把焦点交给搜索框。
    fn handle_keyboard(&mut self, ctx: &egui::Context, actions: &mut Vec<Action>) {
        let search_id = egui::Id::new(SEARCH_ID);
        let search_focused = ctx.memory(|m| m.has_focus(search_id));
        let modal_open = self.preview_open || self.edit_open;

        let mut focus_search = false;
        let mut move_delta = 0isize;
        let mut copy_selected = false;
        let mut remove_selected = false;
        let mut hide = false;
        let mut close_modal = false;
        let mut digit: Option<usize> = None;
        let mut clear_query = false;

        ctx.input(|i| {
            if i.modifiers.ctrl && i.key_pressed(egui::Key::F) {
                focus_search = true;
            }
            if modal_open {
                if i.key_pressed(egui::Key::Escape) {
                    close_modal = true;
                }
                return;
            }
            if i.key_pressed(egui::Key::ArrowDown) {
                move_delta = 1;
            }
            if i.key_pressed(egui::Key::ArrowUp) {
                move_delta = -1;
            }
            if i.key_pressed(egui::Key::Enter) {
                copy_selected = true;
            }
            if i.key_pressed(egui::Key::Escape) {
                if search_focused && !self.query.is_empty() {
                    clear_query = true;
                } else {
                    hide = true;
                }
            }
            if !search_focused {
                if i.key_pressed(egui::Key::Delete) {
                    remove_selected = true;
                }
                for (n, key) in DIGIT_KEYS.iter().enumerate() {
                    if i.key_pressed(*key) {
                        digit = Some(n);
                    }
                }
            }
        });

        if focus_search {
            ctx.memory_mut(|m| m.request_focus(search_id));
        }
        if close_modal {
            if self.preview_open {
                self.close_preview();
            }
            if self.edit_open {
                self.close_edit();
            }
            return;
        }
        if clear_query {
            self.query.clear();
            self.dirty = true;
        }
        if hide {
            self.hide_window(ctx);
            return;
        }

        let len = self.rows.len();
        if move_delta != 0 && len > 0 {
            let next = match (self.selected, move_delta) {
                // 无选中时：↓ 选第一行，↑ 选最后一行
                (None, d) if d > 0 => 0,
                (None, _) => len - 1,
                (Some(current), d) => {
                    (current as isize + d).clamp(0, len as isize - 1) as usize
                }
            };
            if self.selected != Some(next) {
                self.selected = Some(next);
                self.selected_id = self.rows.get(next).map(|r| r.id);
                self.scroll_to_selected = true;
            }
        }
        if copy_selected {
            if let Some(row) = self.selected.and_then(|s| self.rows.get(s)) {
                actions.push(Action::Copy(row.id));
            }
        }
        if remove_selected {
            if let Some(row) = self.selected.and_then(|s| self.rows.get(s)) {
                actions.push(Action::Remove(row.id));
            }
        }
        if let Some(n) = digit {
            if let Some(row) = self.rows.get(n) {
                self.selected = Some(n);
                self.selected_id = Some(row.id);
                actions.push(Action::Copy(row.id));
            }
        }
    }

    fn close_preview(&mut self) {
        self.preview_open = false;
        self.preview_id = None;
        self.preview_tex = None;
        self.preview_loading = false;
    }

    fn close_edit(&mut self) {
        self.edit_open = false;
        self.edit_id = None;
        self.edit_buf.clear();
    }

    fn show_preview_window(&mut self, ctx: &egui::Context, actions: &mut Vec<Action>) {
        if !self.preview_open {
            return;
        }
        let title = match self.preview_id.and_then(|id| self.entries.iter().find(|e| e.id == id)) {
            Some(entry) => format!("图片预览 · {}", entry.cache.time),
            None => {
                self.close_preview();
                return;
            }
        };
        let tex = self.preview_tex.clone();
        let loading = self.preview_loading;
        let mut open = true;
        let mut copy_clicked = false;
        let mut close_clicked = false;

        egui::Window::new(title)
            .open(&mut open)
            .resizable(true)
            .default_size([640.0, 480.0])
            .show(ctx, |ui| {
                if loading {
                    ui.vertical_centered(|ui| {
                        ui.add_space(24.0);
                        ui.label("正在解码图片…");
                    });
                } else if let Some(tex) = &tex {
                    let available = ui.available_size();
                    let scale = (available.x / tex.size()[0] as f32)
                        .min(available.y / tex.size()[1] as f32)
                        .min(1.0);
                    let size = [tex.size()[0] as f32 * scale, tex.size()[1] as f32 * scale];
                    ui.add(egui::Image::new(tex).max_size(size.into()));
                } else {
                    ui.label("图片已损坏或无法加载");
                }
                ui.horizontal(|ui| {
                    if ui.button("📋 复制图片").clicked() {
                        copy_clicked = true;
                    }
                    if ui.button("关闭").clicked() {
                        close_clicked = true;
                    }
                });
            });

        if !open || close_clicked {
            self.close_preview();
        } else if copy_clicked {
            if let Some(id) = self.preview_id {
                actions.push(Action::Copy(id));
            }
        }
    }

    fn show_edit_window(&mut self, ctx: &egui::Context, actions: &mut Vec<Action>) {
        if !self.edit_open {
            return;
        }
        let mut open = true;
        let mut save_only = false;
        let mut save_copy = false;
        let mut close_clicked = false;
        let mut buf = std::mem::take(&mut self.edit_buf);

        egui::Window::new("查看 / 编辑文本")
            .open(&mut open)
            .resizable(true)
            .default_size([560.0, 420.0])
            .show(ctx, |ui| {
                ui.horizontal_wrapped(|ui| {
                    if ui.small_button("去换行").clicked() {
                        buf = buf.lines().collect::<Vec<_>>().join(" ");
                    }
                    if ui.small_button("去多余空格").clicked() {
                        buf = buf.split_whitespace().collect::<Vec<_>>().join(" ");
                    }
                    if ui.small_button("JSON 美化").clicked() {
                        buf = pretty_json(&buf);
                    }
                    if ui.small_button("大写").clicked() {
                        buf = buf.to_uppercase();
                    }
                    if ui.small_button("小写").clicked() {
                        buf = buf.to_lowercase();
                    }
                    if ui.small_button("去首尾空白").clicked() {
                        buf = buf.trim().to_string();
                    }
                });
                ui.add(
                    egui::TextEdit::multiline(&mut buf)
                        .desired_rows(16)
                        .desired_width(f32::INFINITY),
                );
                ui.horizontal(|ui| {
                    if ui.button("💾 保存并复制").clicked() {
                        save_copy = true;
                    }
                    if ui.button("仅保存").clicked() {
                        save_only = true;
                    }
                    if ui.button("取消").clicked() {
                        close_clicked = true;
                    }
                });
            });

        self.edit_buf = buf;
        if !open || close_clicked {
            self.close_edit();
            return;
        }
        if save_only || save_copy {
            let (text, truncated) = truncate_text(self.edit_buf.clone());
            if let Some(id) = self.edit_id {
                let entries = self.entries_mut();
                if let Some(entry) = entries.iter_mut().find(|e| e.id == id) {
                    if let ClipContent::Text { text: slot } = &mut entry.content {
                        *slot = text.clone();
                        entry.refresh_cache();
                    }
                }
                self.entries_dirty = true;
                self.dirty = true;
                if truncated {
                    self.notify("文本超过 128KB，已截断保存");
                } else {
                    self.notify("已保存修改");
                }
            }
            if save_copy {
                if let Some(id) = self.edit_id {
                    actions.push(Action::Copy(id));
                }
            }
            self.close_edit();
        }
    }

    fn apply_action(&mut self, action: Action, ctx: &egui::Context) {
        match action {
            Action::Copy(id) => {
                // 先取出所需数据的拥有版本，避免持有 entries 借用时修改 self
                let payload = self.entries.iter().find(|e| e.id == id).map(|e| match &e.content {
                    ClipContent::Text { text } => CopyPayload::Text(text.clone()),
                    ClipContent::Image { file, .. } => {
                        CopyPayload::Image(self.data_dir.join("images").join(file))
                    }
                });
                let Some(payload) = payload else { return };
                match payload {
                    CopyPayload::Text(text) => {
                        let _ = self.io_tx.send(IoCommand::CopyText(text));
                    }
                    CopyPayload::Image(path) => {
                        let _ = self.io_tx.send(IoCommand::CopyImage(path));
                    }
                }
                self.notify("已复制");
                // 粘贴命令与复制命令走同一通道，顺序有保证：先写剪贴板再模拟按键
                if self.settings.paste_after_copy {
                    #[cfg(windows)]
                    {
                        let hwnd = crate::tray::last_foreground();
                        if hwnd != 0 {
                            let _ = self.io_tx.send(IoCommand::PasteToWindow(hwnd));
                        }
                    }
                }
                if self.settings.hide_on_copy {
                    self.hide_window(ctx);
                }
            }
            Action::TogglePin(id) => {
                if let Some(entry) = self.entries_mut().iter_mut().find(|e| e.id == id) {
                    entry.pinned = !entry.pinned;
                }
                self.entries_dirty = true;
                self.dirty = true;
            }
            Action::Remove(id) => {
                let images_dir = self.data_dir.join("images");
                let mut files: Vec<PathBuf> = Vec::new();
                let entries = self.entries_mut();
                if let Some(pos) = entries.iter().position(|e| e.id == id) {
                    let entry = entries.remove(pos);
                    // 引用计数兜底：仅当没有其他条目引用同一文件时才删除物理文件
                    if let ClipContent::Image { file, thumb, .. } = entry.content {
                        let still_used = entries.iter().any(|e| match &e.content {
                            ClipContent::Image { file: f, thumb: t, .. } => f == &file || t == &thumb,
                            _ => false,
                        });
                        if !still_used {
                            files.push(images_dir.join(&file));
                            files.push(images_dir.join(&thumb));
                        }
                    }
                }
                if !files.is_empty() {
                    let _ = self.io_tx.send(IoCommand::DeleteFiles(files));
                }
                if self.preview_id == Some(id) {
                    self.close_preview();
                }
                if self.edit_id == Some(id) {
                    self.close_edit();
                }
                self.entries_dirty = true;
                self.dirty = true;
                self.notify("已删除该条记录");
            }
            Action::Preview(id) => {
                let path = self.entries.iter().find(|e| e.id == id).and_then(|e| match &e.content {
                    ClipContent::Image { file, .. } => {
                        Some(self.data_dir.join("images").join(file))
                    }
                    _ => None,
                });
                let Some(path) = path else { return };
                // 丢弃旧纹理：只保留当前预览的一张，避免多张大图累积占用显存
                self.preview_tex = None;
                self.preview_id = Some(id);
                self.preview_loading = true;
                self.preview_open = true;
                let _ = self.io_tx.send(IoCommand::LoadPreview { id, path });
            }
            Action::Edit(id) => {
                let text = self
                    .entries
                    .iter()
                    .find(|e| e.id == id)
                    .and_then(|e| e.text().map(str::to_string));
                let Some(text) = text else { return };
                self.edit_buf = text;
                self.edit_id = Some(id);
                self.edit_open = true;
            }
            Action::Clear => {
                if self.settings.confirm_clear {
                    let now = Instant::now();
                    let armed = self.clear_confirm_until.is_some_and(|t| t > now);
                    if !armed {
                        self.clear_confirm_until = Some(now + Duration::from_secs(3));
                        self.notify("3 秒内再次点击「清空」确认删除全部历史");
                        return;
                    }
                }
                self.clear_all();
                self.notify("历史已清空");
            }
        }
    }

    /// 落盘：带最小间隔限流，连续复制合并为一次写盘。
    fn maybe_save(&mut self, ctx: &egui::Context, force: bool) {
        if !self.entries_dirty {
            return;
        }
        let now = Instant::now();
        if !force && now.duration_since(self.last_save) < SAVE_INTERVAL {
            // 稍后再落盘：只需预约一次重绘，无需定时轮询
            ctx.request_repaint_after(SAVE_INTERVAL + Duration::from_millis(20));
            return;
        }
        self.last_save = now;
        self.entries_dirty = false;
        let _ = self.save_tx.send(SaveCommand::Entries(self.entries.clone()));
    }

    fn export_backup(&self) {
        let name = format!(
            "clipboard-backup-{}.json",
            chrono::Local::now().format("%Y%m%d-%H%M%S")
        );
        let path = self.data_dir.join(name);
        match serde_json::to_string_pretty(&*self.entries) {
            Ok(json) => {
                if let Err(e) = std::fs::write(&path, json) {
                    crate::storage::log(&format!("导出备份失败: {e}"));
                }
            }
            Err(e) => crate::storage::log(&format!("序列化备份失败: {e}")),
        }
    }
}

impl eframe::App for App {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        // 拦截 Alt+F4 / 系统菜单关闭：直接放行会跳过落盘与托盘清理，留下幽灵图标
        let close_requested = ctx.input(|i| {
            i.viewport()
                .events
                .iter()
                .any(|e| matches!(e, egui::ViewportEvent::Close))
        });
        if close_requested {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            self.quit();
        }

        self.handle_events(ctx);
        if self.toast.as_ref().is_some_and(|t| t.until <= Instant::now()) {
            self.toast = None;
        }
        if self.clear_confirm_until.is_some_and(|t| t <= Instant::now()) {
            self.clear_confirm_until = None;
        }
        // 提示条与"确认清空"都有到期时间：预约一次到期后的重绘，无需定时轮询
        let next_expiry = [self.toast.as_ref().map(|t| t.until), self.clear_confirm_until]
            .into_iter()
            .flatten()
            .min();
        if let Some(until) = next_expiry {
            let wait = until.saturating_duration_since(Instant::now());
            ctx.request_repaint_after(wait + Duration::from_millis(40));
        }
        // 事件处理可能已改变 entries，必须在读取 rows/filtered 之前重建
        if self.dirty {
            self.rebuild();
        }

        if self.first_frame {
            self.first_frame = false;
            // eframe 会在首帧无条件把窗口设为可见，覆盖 with_visible(false)，
            // 这里按实际意图补发一次隐藏，保证 --minimized 真的不弹窗。
            if !self.visible.load(Ordering::Relaxed) {
                ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false));
            }
        }

        // 失去焦点时记录当前前台窗口，供"复制后粘贴到上一个窗口"使用
        let focused = ctx.input(|i| i.viewport().focused.unwrap_or(false));
        if self.was_focused && !focused {
            #[cfg(windows)]
            crate::tray::record_foreground();
        }
        self.was_focused = focused;

        let mut actions: Vec<Action> = Vec::new();
        self.handle_keyboard(ctx, &mut actions);
        self.show_preview_window(ctx, &mut actions);
        self.show_edit_window(ctx, &mut actions);

        // 把闭包需要的状态全部取到局部变量，避免在 UI 闭包里借用 self
        let mut query = std::mem::take(&mut self.query);
        let mut settings = self.settings.clone();
        let mut filter = self.filter;
        let mut selected = self.selected;
        let mut selected_id = self.selected_id;
        let visible = self.visible.clone();
        let rows = std::mem::take(&mut self.rows);
        let mut textures = std::mem::take(&mut self.textures);
        let mut texture_clock = self.texture_clock;
        let data_dir = self.data_dir.clone();
        let stats_total = self.stats.total;
        let stats_images = self.stats.images;
        let stats_size = self.stats.size.clone();
        let toast_text = self
            .toast
            .as_ref()
            .map(|t| t.text.clone())
            .unwrap_or_default();
        let clear_armed = self.clear_confirm_until.is_some();
        let scroll_to_selected = self.scroll_to_selected;
        self.scroll_to_selected = false;
        let settings_height = self.settings_height;

        let mut query_changed = false;
        let mut settings_changed = false;
        let mut export = false;
        let mut new_settings_height = settings_height;

        egui::CentralPanel::default().show(ctx, |ui| {
            ui.spacing_mut().item_spacing.y = 6.0;

            ui.horizontal(|ui| {
                ui.heading("📋 剪贴板管理器");
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.small_button("⬇ 隐藏到托盘").clicked() {
                        visible.store(false, Ordering::Relaxed);
                        ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false));
                    }
                    ui.small(format!("{stats_total} 条 · {stats_images} 图 · {stats_size}"));
                });
            });

            ui.horizontal(|ui| {
                ui.label("🔍");
                let response = ui.add(
                    egui::TextEdit::singleline(&mut query)
                        .id(egui::Id::new(SEARCH_ID))
                        .hint_text("搜索历史内容…（图片可按尺寸搜索）")
                        .desired_width(f32::INFINITY),
                );
                if response.changed() {
                    query_changed = true;
                }
                if ui.small_button("✕").clicked() {
                    query.clear();
                    query_changed = true;
                }
            });

            ui.horizontal(|ui| {
                if ui.selectable_label(filter == Filter::All, "全部").clicked() {
                    filter = Filter::All;
                }
                if ui.selectable_label(filter == Filter::Text, "文本").clicked() {
                    filter = Filter::Text;
                }
                if ui.selectable_label(filter == Filter::Image, "图片").clicked() {
                    filter = Filter::Image;
                }
                if ui.selectable_label(filter == Filter::Pinned, "📌 固定").clicked() {
                    filter = Filter::Pinned;
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let label = if clear_armed { "⚠ 确认清空？" } else { "🗑 清空" };
                    if ui.small_button(label).clicked() {
                        actions.push(Action::Clear);
                    }
                });
            });

            ui.separator();

            if rows.is_empty() {
                ui.vertical_centered(|ui| {
                    ui.add_space(48.0);
                    ui.label("暂无记录，复制点什么试试吧");
                });
            } else {
                // 底部空间按设置面板上一帧的实际高度预留，展开设置时提示条不会被挤出窗口
                let reserve = settings_height + FOOTER_RESERVE;
                let list_h = (ui.available_height() - reserve).max(ROW_H * 2.0);
                let mut area = egui::ScrollArea::vertical()
                    .auto_shrink([false, false])
                    .max_height(list_h);
                if scroll_to_selected {
                    if let Some(sel) = selected {
                        let pitch = ROW_H + ui.spacing().item_spacing.y;
                        area = area
                            .vertical_scroll_offset((sel as f32 * pitch - list_h * 0.4).max(0.0));
                    }
                }
                area.show_rows(ui, ROW_H, rows.len(), |ui, range| {
                    for i in range {
                        let row = &rows[i];
                        let is_selected = selected == Some(i);
                        let fill = if is_selected {
                            egui::Color32::from_rgb(48, 60, 82)
                        } else if row.pinned {
                            egui::Color32::from_rgb(58, 52, 30)
                        } else {
                            egui::Color32::from_rgb(37, 38, 42)
                        };

                        let (rect, row_response) = ui.allocate_exact_size(
                            egui::vec2(ui.available_width(), ROW_H),
                            egui::Sense::click(),
                        );
                        ui.painter().rect_filled(rect, 6.0, fill);
                        if is_selected {
                            ui.painter().rect_stroke(
                                rect,
                                6.0,
                                egui::Stroke::new(1.5, egui::Color32::from_rgb(96, 165, 250)),
                                egui::StrokeKind::Inside,
                            );
                        }

                        let mut button_clicked = false;
                        let inner = rect.shrink2(egui::vec2(ROW_PAD_X, ROW_PAD_Y));
                        // 必须用 new_child：allocate_new_ui 会在闭包结束后按子 Ui 的
                        // min_rect 推进父光标，导致光标倒退到本行内部，行与行重叠、
                        // 点击区域错位。
                        let mut child =
                            ui.new_child(egui::UiBuilder::new().max_rect(inner));
                        child.horizontal(|child| {
                            if let Some(thumb) = &row.cache.thumb {
                                let path = data_dir.join("images").join(&**thumb);
                                match load_thumb(
                                    ctx,
                                    &mut textures,
                                    &mut texture_clock,
                                    thumb,
                                    &path,
                                ) {
                                    Some(tex) => {
                                        child.add(
                                            egui::Image::new(&tex)
                                                .max_size([ROW_INNER_H, ROW_INNER_H].into()),
                                        );
                                    }
                                    None => {
                                        child.label("🖼");
                                    }
                                }
                            } else {
                                child.label("📝");
                            }

                            child.vertical(|child| {
                                child.add(
                                    egui::Label::new(egui::RichText::new(
                                        row.cache.preview.as_str(),
                                    ))
                                    .truncate(),
                                );
                                child.horizontal(|child| {
                                    child.small(row.cache.time.as_str());
                                    child.small("·");
                                    child.small(row.cache.detail.as_str());
                                });
                            });

                            child.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |child| {
                                    if child.small_button("✕").clicked() {
                                        button_clicked = true;
                                        actions.push(Action::Remove(row.id));
                                    }
                                    let pin = if row.pinned { "📌" } else { "📍" };
                                    if child.small_button(pin).clicked() {
                                        button_clicked = true;
                                        actions.push(Action::TogglePin(row.id));
                                    }
                                    if row.is_image {
                                        if child.small_button("🔍").clicked() {
                                            button_clicked = true;
                                            actions.push(Action::Preview(row.id));
                                        }
                                    } else if child.small_button("✏").clicked() {
                                        button_clicked = true;
                                        actions.push(Action::Edit(row.id));
                                    }
                                },
                            );
                        });

                        if row_response.clicked() && !button_clicked {
                            selected = Some(i);
                            selected_id = Some(row.id);
                            actions.push(Action::Copy(row.id));
                        }
                    }
                });
            }

            ui.separator();

            let settings_response = ui.collapsing("⚙ 设置", |ui| {
                ui.horizontal(|ui| {
                    ui.label("最多保留:");
                    if ui
                        .add(egui::DragValue::new(&mut settings.max_entries).range(10..=5000))
                        .changed()
                    {
                        settings_changed = true;
                    }
                    ui.label("条");
                });
                if ui.checkbox(&mut settings.listen_enabled, "监听剪贴板变化").changed() {
                    settings_changed = true;
                }
                if ui.checkbox(&mut settings.capture_images, "记录图片到历史").changed() {
                    settings_changed = true;
                }
                if ui
                    .checkbox(&mut settings.hotkey_enabled, "全局热键 Ctrl+Shift+V")
                    .changed()
                {
                    settings_changed = true;
                }
                if ui.checkbox(&mut settings.hide_on_copy, "复制后自动隐藏窗口").changed() {
                    settings_changed = true;
                }
                if ui
                    .checkbox(&mut settings.paste_after_copy, "复制后直接粘贴到上一个窗口")
                    .changed()
                {
                    settings_changed = true;
                }
                if ui.checkbox(&mut settings.confirm_clear, "清空历史前二次确认").changed() {
                    settings_changed = true;
                }
                if ui.checkbox(&mut settings.launch_on_startup, "开机自动启动").changed() {
                    settings_changed = true;
                    #[cfg(windows)]
                    crate::tray::set_run_at_startup(settings.launch_on_startup);
                }
                ui.horizontal(|ui| {
                    if ui.button("💾 导出历史备份").clicked() {
                        export = true;
                    }
                    ui.small("备份保存在数据目录");
                });
                ui.small("数据目录: %APPDATA%\\clipboard-manager");
            });
            new_settings_height = settings_response.header_response.rect.height()
                + settings_response
                    .body_response
                    .map(|r| r.rect.height())
                    .unwrap_or(0.0);

            ui.small("↑↓ 选择 · Enter 复制 · Del 删除 · 1-9 直选 · Ctrl+F 搜索 · Esc 隐藏");

            if !toast_text.is_empty() {
                egui::Frame::NONE
                    .fill(egui::Color32::from_rgb(30, 70, 45))
                    .corner_radius(5.0)
                    .inner_margin(egui::Margin::symmetric(8, 5))
                    .show(ui, |ui| {
                        ui.colored_label(
                            egui::Color32::from_rgb(160, 230, 180),
                            toast_text.as_str(),
                        );
                    });
            }
        });

        // 归还闭包期间借出的状态
        self.query = query;
        self.rows = rows;
        self.textures = textures;
        self.texture_clock = texture_clock;
        self.selected = selected;
        self.selected_id = selected_id;
        self.settings_height = new_settings_height;
        if self.filter != filter || query_changed {
            self.filter = filter;
            self.dirty = true;
        }
        if self.dirty {
            self.rebuild();
        }

        for action in actions {
            self.apply_action(action, ctx);
        }
        if self.dirty {
            self.rebuild();
        }

        if settings_changed {
            let new_hotkey = settings.hotkey_enabled;
            self.settings = settings.clone();
            let _ = self.io_tx.send(IoCommand::Settings(settings.clone()));
            let _ = self.save_tx.send(SaveCommand::Settings(settings.clone()));
            if new_hotkey != self.hotkey_applied {
                self.hotkey_applied = new_hotkey;
                let _ = self.tray_tx.send(TrayCommand::SetHotkey(new_hotkey));
                #[cfg(windows)]
                crate::tray::wake();
            }
            self.trim_after_settings();
        }

        if export {
            self.export_backup();
            self.notify("备份已导出到数据目录");
        }

        self.maybe_save(ctx, false);
    }
}

impl App {
    /// 设置变更后裁剪历史，并清理不再被引用的图片文件。
    fn trim_after_settings(&mut self) {
        let max = self.settings.max_entries;
        let entries = self.entries_mut();
        let removed = trim_entries(entries, max);
        self.delete_removed_images(removed);
        self.entries_dirty = true;
        self.dirty = true;
    }
}

/// 在滚动闭包内按需加载缩略图纹理，命中缓存时只更新 LRU 序号。
fn load_thumb(
    ctx: &egui::Context,
    textures: &mut HashMap<Arc<str>, TextureEntry>,
    clock: &mut u64,
    key: &Arc<str>,
    path: &PathBuf,
) -> Option<egui::TextureHandle> {
    *clock += 1;
    if let Some(entry) = textures.get_mut(key) {
        entry.used_at = *clock;
        return Some(entry.handle.clone());
    }
    let image = image::open(path).ok()?.to_rgba8();
    let (w, h) = (image.width() as usize, image.height() as usize);
    let color = egui::ColorImage::from_rgba_unmultiplied([w, h], image.as_raw());
    let handle = ctx.load_texture(&**key, color, egui::TextureOptions::LINEAR);
    textures.insert(key.clone(), TextureEntry { handle: handle.clone(), used_at: *clock });
    if textures.len() > MAX_CACHED_TEXTURES {
        let oldest = textures
            .iter()
            .min_by_key(|(_, v)| v.used_at)
            .map(|(k, _)| k.clone());
        if let Some(oldest) = oldest {
            textures.remove(&oldest);
        }
    }
    Some(handle)
}

fn compute_stats(entries: &[ClipEntry]) -> Stats {
    let mut images = 0usize;
    let mut bytes = 0u64;
    for entry in entries {
        match &entry.content {
            ClipContent::Text { text } => bytes += text.len() as u64,
            ClipContent::Image { bytes: b, .. } => {
                images += 1;
                bytes += *b;
            }
        }
    }
    let size = if bytes >= 1024 * 1024 {
        format!("{:.1} MB", bytes as f64 / (1024.0 * 1024.0))
    } else {
        format!("{:.1} KB", bytes as f64 / 1024.0)
    };
    Stats { total: entries.len(), images, size }
}

/// 尝试把文本按 JSON 解析并美化；不是合法 JSON 时原样返回。
fn pretty_json(text: &str) -> String {
    match serde_json::from_str::<serde_json::Value>(text) {
        Ok(value) => serde_json::to_string_pretty(&value).unwrap_or_else(|_| text.to_string()),
        Err(_) => text.to_string(),
    }
}
