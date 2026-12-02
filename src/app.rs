//! 主线程独占状态 + 事件驱动 UI：零克隆、LRU 纹理缓存、图片预览与完整交互。

use crate::event::{AppEvent, IoTx, SaveCommand, SaveTx, EventRx};
use crate::model::{trim_entries, ClipContent, ClipEntry, Filter, Settings, Toast};
use eframe::egui;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Instant;

const MAX_CACHED_TEXTURES: usize = 60;

#[derive(Debug)]
enum Action {
    Copy(u64),
    TogglePin(u64),
    Remove(u64),
    Preview(u64),
    Clear,
}

struct TextureEntry {
    handle: egui::TextureHandle,
    used_at: u64,
}

struct RowData {
    id: u64,
    is_image: bool,
    pinned: bool,
    preview: String,
    time: String,
    thumb: Option<String>,
}

impl RowData {
    fn from_entry(e: &ClipEntry) -> Self {
        let thumb = match &e.content {
            ClipContent::Image { thumb, .. } => Some(thumb.clone()),
            _ => None,
        };
        Self {
            id: e.id,
            is_image: e.is_image(),
            pinned: e.pinned,
            preview: {
                let mut s = String::new();
                if e.pinned { s.push_str("📌 "); }
                s.push_str(&e.preview());
                s
            },
            time: e.time_string(),
            thumb,
        }
    }
}

pub struct App {
    event_rx: EventRx,
    save_tx: SaveTx,
    io_tx: IoTx,
    visible: Arc<AtomicBool>,
    data_dir: PathBuf,

    entries: Vec<ClipEntry>,
    settings: Settings,
    next_id: u64,

    query: String,
    filter: Filter,
    filtered: Vec<usize>,
    filter_dirty: bool,

    /// 缩略图纹理 LRU 缓存：文件名 → 纹理与最近使用序号
    textures: HashMap<String, TextureEntry>,
    texture_clock: u64,
    /// 正在预览的原图条目 id
    preview_id: Option<u64>,
    preview_textures: HashMap<u64, egui::TextureHandle>,
    preview_open: bool,

    entries_dirty: bool,
    toast: Option<Toast>,
}

impl App {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        event_rx: EventRx,
        save_tx: SaveTx,
        io_tx: IoTx,
        visible: Arc<AtomicBool>,
        data_dir: PathBuf,
        entries: Vec<ClipEntry>,
        settings: Settings,
        next_id: u64,
    ) -> Self {
        let mut app = Self {
            event_rx,
            save_tx,
            io_tx,
            visible,
            data_dir,
            entries,
            settings,
            next_id,
            query: String::new(),
            filter: Filter::All,
            filtered: Vec::new(),
            filter_dirty: true,
            textures: HashMap::new(),
            texture_clock: 0,
            preview_id: None,
            preview_textures: HashMap::new(),
            preview_open: false,
            entries_dirty: false,
            toast: None,
        };
        app.rebuild_filter();
        app.prune_orphan_images();
        app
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

    fn prune_orphan_images(&mut self) {
        let mut referenced = std::collections::HashSet::new();
        for entry in &self.entries {
            if let ClipContent::Image { file, thumb, .. } = &entry.content {
                referenced.insert(file.clone());
                referenced.insert(thumb.clone());
            }
        }
        let orphaned: Vec<PathBuf> = self.image_paths().into_iter()
            .filter(|p| p.file_name().and_then(|n| n.to_str())
                .map(|n| !referenced.contains(n)).unwrap_or(false))
            .collect();
        if !orphaned.is_empty() {
            let _ = self.io_tx.send(crate::event::IoCommand::DeleteFiles(orphaned));
        }
    }

    fn rebuild_filter(&mut self) {
        let needle = self.query.trim().to_lowercase();
        self.filtered.clear();
        for (i, entry) in self.entries.iter().enumerate() {
            let by_filter = match self.filter {
                Filter::All => true,
                Filter::Text => !entry.is_image(),
                Filter::Image => entry.is_image(),
                Filter::Pinned => entry.pinned,
            };
            let by_query = needle.is_empty() || entry.search_text().contains(&needle);
            if by_filter && by_query {
                self.filtered.push(i);
            }
        }
        self.filter_dirty = false;
    }

    fn handle_events(&mut self, ctx: &egui::Context) {
        while let Ok(event) = self.event_rx.try_recv() {
            match event {
                AppEvent::NewText(text) => {
                    let same = matches!(self.entries.first().map(|e| &e.content),
                        Some(ClipContent::Text { text: t }) if t == &text);
                    if same { continue; }
                    let entry = ClipEntry::new_text(self.next_id, text);
                    self.next_id += 1;
                    let max = self.settings.max_entries;
                    self.entries.insert(0, entry);
                    trim_entries(&mut self.entries, max);
                    self.entries_dirty = true;
                    self.filter_dirty = true;
                    ctx.request_repaint();
                }
                AppEvent::NewImage { file, thumb, width, height, bytes } => {
                    // 按内容 hash 命名，同一图片天然共享文件：若历史已存在相同文件，
                    // 移除旧条目并让新条目升到顶部，避免多条目共享文件导致删除时误删。
                    self.entries.retain(|e| match &e.content {
                        ClipContent::Image { file: f, .. } => f != &file,
                        _ => true,
                    });
                    let entry = ClipEntry::new_image(self.next_id, file, thumb, width, height, bytes);
                    self.next_id += 1;
                    let max = self.settings.max_entries;
                    self.entries.insert(0, entry);
                    trim_entries(&mut self.entries, max);
                    self.entries_dirty = true;
                    self.filter_dirty = true;
                    ctx.request_repaint();
                }
                AppEvent::ClearHistory => {
                    self.entries.clear();
                    self.textures.clear();
                    self.preview_textures.clear();
                    self.preview_open = false;
                    self.entries_dirty = true;
                    self.filter_dirty = true;
                    let _ = self.io_tx.send(crate::event::IoCommand::DeleteFiles(self.image_paths()));
                    let _ = self.io_tx.send(crate::event::IoCommand::ResetBaseline);
                    self.notify("历史已清空");
                    ctx.request_repaint();
                }
                AppEvent::Notify(text) => {
                    self.notify(text);
                    ctx.request_repaint();
                }
                AppEvent::Quit => {
                    crate::storage::save_entries(&self.entries);
                    crate::storage::save_settings(&self.settings);
                    let _ = self.io_tx.send(crate::event::IoCommand::Shutdown);
                    #[cfg(windows)]
                    {
                        crate::tray::request_tray_cleanup();
                        std::thread::sleep(std::time::Duration::from_millis(100));
                    }
                    std::process::exit(0);
                }
            }
        }
    }

    /// 预加载可见条目的缩略图纹理（在借用 UI 之前完成）。
    fn ensure_thumb_textures(&mut self, ctx: &egui::Context) {
        let keys: Vec<(String, PathBuf)> = self.filtered.iter()
            .filter_map(|&i| match &self.entries[i].content {
                ClipContent::Image { thumb, .. } => {
                    Some((thumb.clone(), self.data_dir.join("images").join(thumb)))
                }
                _ => None,
            })
            .collect();
        for (key, path) in keys {
            self.thumb_texture(ctx, &key, &path);
        }
    }

    fn thumb_texture(&mut self, ctx: &egui::Context, key: &str, path: &PathBuf) -> Option<egui::TextureHandle> {
        self.texture_clock += 1;
        if let Some(entry) = self.textures.get_mut(key) {
            entry.used_at = self.texture_clock;
            return Some(entry.handle.clone());
        }
        let image = image::open(path).ok()?.to_rgba8();
        let (w, h) = (image.width() as usize, image.height() as usize);
        let color = egui::ColorImage::from_rgba_unmultiplied([w, h], image.as_raw());
        let handle = ctx.load_texture(key, color, egui::TextureOptions::LINEAR);
        self.textures.insert(key.to_string(), TextureEntry { handle: handle.clone(), used_at: self.texture_clock });
        if self.textures.len() > MAX_CACHED_TEXTURES {
            if let Some(oldest) = self.textures.iter().min_by_key(|(_, v)| v.used_at).map(|(k, _)| k.clone()) {
                self.textures.remove(&oldest);
            }
        }
        Some(handle)
    }

    fn preview_texture(&mut self, ctx: &egui::Context, id: u64, path: &PathBuf) -> Option<egui::TextureHandle> {
        if let Some(h) = self.preview_textures.get(&id) { return Some(h.clone()); }
        let image = image::open(path).ok()?.to_rgba8();
        let (w, h) = (image.width() as usize, image.height() as usize);
        let color = egui::ColorImage::from_rgba_unmultiplied([w, h], image.as_raw());
        let handle = ctx.load_texture(format!("preview_{id}"), color, egui::TextureOptions::LINEAR);
        self.preview_textures.insert(id, handle.clone());
        Some(handle)
    }

    fn storage_stats(&self) -> (usize, usize, String) {
        let images = self.entries.iter().filter(|e| e.is_image()).count();
        let bytes: u64 = self.entries.iter().map(|e| match &e.content {
            ClipContent::Image { bytes, .. } => *bytes,
            ClipContent::Text { text } => text.len() as u64,
        }).sum();
        let size = if bytes >= 1024 * 1024 {
            format!("{:.1} MB", bytes as f64 / (1024.0 * 1024.0))
        } else {
            format!("{:.1} KB", bytes as f64 / 1024.0)
        };
        (self.entries.len(), images, size)
    }

    fn export_backup(&self) {
        let name = format!("clipboard-backup-{}.json", chrono::Local::now().format("%Y%m%d-%H%M%S"));
        let path = self.data_dir.join(name);
        match serde_json::to_string_pretty(&self.entries) {
            Ok(json) => {
                if let Err(e) = std::fs::write(&path, json) {
                    eprintln!("[clipboard-manager] 导出失败: {e}");
                }
            }
            Err(e) => eprintln!("[clipboard-manager] 导出失败: {e}"),
        }
    }
}

impl eframe::App for App {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.handle_events(ctx);
        if self.toast.as_ref().is_some_and(|t| t.until <= Instant::now()) {
            self.toast = None;
        }
        // 关键：事件（新内容/清空）可能已改变 entries，必须在任何读取 filtered 之前重建，
        // 否则清空/裁剪后 filtered 中的旧索引会导致越界 panic。
        if self.filter_dirty {
            self.rebuild_filter();
        }

        let (total, image_count, storage_size) = self.storage_stats();
        let toast_text = self.toast.as_ref().map(|t| t.text.clone()).unwrap_or_default();

        // 预览窗口（先处理，独立借用）
        if self.preview_open {
            if let Some(id) = self.preview_id {
                let preview_entry = self.entries.iter().find(|e| e.id == id).cloned();
                if let Some(entry) = preview_entry {
                    let image_path = match &entry.content {
                        ClipContent::Image { file, .. } => Some(self.data_dir.join("images").join(file)),
                        _ => None,
                    };
                    if let Some(path) = image_path {
                        let tex = self.preview_texture(ctx, id, &path);
                        let mut open = self.preview_open;
                        let mut copy_clicked = false;
                        let mut close_clicked = false;
                        egui::Window::new(format!("图片预览 · {}", entry.time_string()))
                            .open(&mut open)
                            .resizable(true)
                            .default_size([640.0, 480.0])
                            .show(ctx, |ui| {
                                if let Some(tex) = tex {
                                    let available = ui.available_size();
                                    let scale = (available.x / tex.size()[0] as f32)
                                        .min(available.y / tex.size()[1] as f32).min(1.0);
                                    let size = [tex.size()[0] as f32 * scale, tex.size()[1] as f32 * scale];
                                    ui.add(egui::Image::new(&tex).max_size(size.into()));
                                } else {
                                    ui.label("图片已损坏或无法加载");
                                }
                                ui.horizontal(|ui| {
                                    if ui.button("📋 复制图片").clicked() { copy_clicked = true; }
                                    if ui.button("关闭").clicked() { close_clicked = true; }
                                });
                            });
                        if close_clicked { open = false; }
                        self.preview_open = open;
                        if copy_clicked {
                            if let ClipContent::Image { file, .. } = &entry.content {
                                let p = self.data_dir.join("images").join(file);
                                let _ = self.io_tx.send(crate::event::IoCommand::CopyImage(p));
                                self.notify("已复制图片");
                            }
                        }
                        if !self.preview_open {
                            self.preview_id = None;
                            self.preview_textures.remove(&id);
                        }
                    } else {
                        self.preview_open = false;
                    }
                } else {
                    self.preview_open = false;
                }
            }
        }

        // 预加载列表缩略图纹理
        self.ensure_thumb_textures(ctx);

        // 采集 UI 所需的本地数据
        let rows: Vec<RowData> = self.filtered.iter().map(|&i| RowData::from_entry(&self.entries[i])).collect();
        let thumb_textures: HashMap<String, egui::TextureHandle> = self.textures.iter()
            .map(|(k, v)| (k.clone(), v.handle.clone())).collect();

        let mut query = self.query.clone();
        let mut settings = self.settings.clone();
        let mut filter = self.filter;
        let visible = self.visible.clone();
        let mut actions: Vec<Action> = Vec::new();
        let mut query_changed = false;
        let mut settings_changed = false;
        let mut export = false;

        egui::CentralPanel::default().show(ctx, |ui| {
            ui.spacing_mut().item_spacing.y = 6.0;

            ui.horizontal(|ui| {
                ui.heading("📋 剪贴板管理器");
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.small_button("⬇ 隐藏到托盘").clicked() {
                        visible.store(false, Ordering::Relaxed);
                        ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false));
                    }
                    ui.small(format!("{total} 条 · {image_count} 图 · {storage_size}"));
                });
            });

            ui.horizontal(|ui| {
                ui.label("🔍");
                let response = ui.add(
                    egui::TextEdit::singleline(&mut query)
                        .hint_text("搜索历史内容…（图片可按尺寸搜索）")
                        .desired_width(f32::INFINITY),
                );
                if response.changed() { query_changed = true; }
                if ui.small_button("✕").clicked() {
                    query.clear();
                    query_changed = true;
                }
            });

            ui.horizontal(|ui| {
                if ui.selectable_label(filter == Filter::All, "全部").clicked() { filter = Filter::All; }
                if ui.selectable_label(filter == Filter::Text, "文本").clicked() { filter = Filter::Text; }
                if ui.selectable_label(filter == Filter::Image, "图片").clicked() { filter = Filter::Image; }
                if ui.selectable_label(filter == Filter::Pinned, "📌 固定").clicked() { filter = Filter::Pinned; }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.small_button("🗑 清空").clicked() { actions.push(Action::Clear); }
                });
            });

            ui.separator();

            if rows.is_empty() {
                ui.vertical_centered(|ui| {
                    ui.add_space(48.0);
                    ui.label("暂无记录，复制点什么试试吧");
                });
            } else {
                egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
                    for row in &rows {
                        let fill = if row.pinned {
                            egui::Color32::from_rgb(58, 52, 30)
                        } else {
                            egui::Color32::from_rgb(37, 38, 42)
                        };
                        egui::Frame::NONE
                            .fill(fill)
                            .corner_radius(6.0)
                            .inner_margin(egui::Margin::symmetric(8, 6))
                            .show(ui, |ui| {
                                ui.horizontal(|ui| {
                                    if let Some(thumb) = &row.thumb {
                                        if let Some(tex) = thumb_textures.get(thumb) {
                                            ui.add(egui::Image::new(tex).max_size([44.0, 44.0].into()));
                                        } else {
                                            ui.label("🖼");
                                        }
                                    } else {
                                        ui.label("📝");
                                    }

                                    ui.vertical(|ui| {
                                        let button = egui::Button::new(row.preview.clone()).frame(false);
                                        if ui.add(button).clicked() { actions.push(Action::Copy(row.id)); }
                                        ui.horizontal(|ui| {
                                            ui.small(&row.time);
                                            if row.is_image && ui.small_button("🔍 预览").clicked() {
                                                actions.push(Action::Preview(row.id));
                                            }
                                        });
                                    });

                                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                        if ui.small_button("✕").clicked() { actions.push(Action::Remove(row.id)); }
                                        let pin = if row.pinned { "📌" } else { "📍" };
                                        if ui.small_button(pin).clicked() { actions.push(Action::TogglePin(row.id)); }
                                    });
                                });
                            });
                        ui.add_space(3.0);
                    }
                });
            }

            ui.separator();

            ui.collapsing("⚙ 设置", |ui| {
                ui.horizontal(|ui| {
                    ui.label("最多保留:");
                    if ui.add(egui::DragValue::new(&mut settings.max_entries).range(10..=5000)).changed() {
                        settings_changed = true;
                    }
                    ui.label("条");
                });
                if ui.checkbox(&mut settings.listen_enabled, "监听剪贴板变化").changed() { settings_changed = true; }
                if ui.checkbox(&mut settings.capture_images, "记录图片到历史").changed() { settings_changed = true; }
                if ui.checkbox(&mut settings.hotkey_enabled, "全局热键 Ctrl+Shift+V（重启生效）").changed() { settings_changed = true; }
                if ui.checkbox(&mut settings.launch_on_startup, "开机自动启动").changed() {
                    settings_changed = true;
                    #[cfg(windows)]
                    crate::tray::set_run_at_startup(settings.launch_on_startup);
                }
                ui.horizontal(|ui| {
                    if ui.button("💾 导出历史备份").clicked() { export = true; }
                    ui.small("备份保存在数据目录");
                });
                ui.small("数据目录: %APPDATA%\\clipboard-manager");
            });

            if !toast_text.is_empty() {
                ui.add_space(2.0);
                egui::Frame::NONE
                    .fill(egui::Color32::from_rgb(30, 70, 45))
                    .corner_radius(5.0)
                    .inner_margin(egui::Margin::symmetric(8, 5))
                    .show(ui, |ui| {
                        ui.colored_label(egui::Color32::from_rgb(160, 230, 180), toast_text);
                    });
            }
        });

        // 应用状态变更
        self.query = query;
        if self.filter != filter || query_changed {
            self.filter = filter;
            self.filter_dirty = true;
        }
        if self.filter_dirty { self.rebuild_filter(); }

        for action in actions {
            match action {
                Action::Copy(id) => {
                    if let Some(entry) = self.entries.iter().find(|e| e.id == id) {
                        match &entry.content {
                            ClipContent::Text { text } => {
                                let _ = self.io_tx.send(crate::event::IoCommand::CopyText(text.clone()));
                                self.notify("已复制文本");
                            }
                            ClipContent::Image { file, .. } => {
                                let p = self.data_dir.join("images").join(file);
                                let _ = self.io_tx.send(crate::event::IoCommand::CopyImage(p));
                                self.notify("已复制图片");
                            }
                        }
                    }
                }
                Action::TogglePin(id) => {
                    if let Some(entry) = self.entries.iter_mut().find(|e| e.id == id) {
                        entry.pinned = !entry.pinned;
                    }
                    self.entries_dirty = true;
                    self.filter_dirty = true;
                }
                Action::Remove(id) => {
                    if let Some(pos) = self.entries.iter().position(|e| e.id == id) {
                        let entry = self.entries.remove(pos);
                        // 引用计数兜底：仅当没有剩余条目引用该文件时才删除物理文件。
                        let files: Vec<PathBuf> = match entry.content {
                            ClipContent::Image { file, thumb, .. } => {
                                let still_used = self.entries.iter().any(|e| match &e.content {
                                    ClipContent::Image { file: f, thumb: t, .. } => f == &file || t == &thumb,
                                    _ => false,
                                });
                                if still_used {
                                    Vec::new()
                                } else {
                                    vec![
                                        self.data_dir.join("images").join(&file),
                                        self.data_dir.join("images").join(&thumb),
                                    ]
                                }
                            }
                            _ => Vec::new(),
                        };
                        if !files.is_empty() {
                            let _ = self.io_tx.send(crate::event::IoCommand::DeleteFiles(files));
                        }
                        self.preview_textures.remove(&id);
                    }
                    self.entries_dirty = true;
                    self.filter_dirty = true;
                    self.notify("已删除该条记录");
                }
                Action::Preview(id) => {
                    // 只保留当前预览的全尺寸纹理，避免多张 32MP 原图纹理累积占用显存
                    self.preview_textures.clear();
                    self.preview_id = Some(id);
                    self.preview_open = true;
                }
                Action::Clear => {
                    self.entries.clear();
                    self.textures.clear();
                    self.preview_textures.clear();
                    self.preview_open = false;
                    self.entries_dirty = true;
                    self.filter_dirty = true;
                    let _ = self.io_tx.send(crate::event::IoCommand::DeleteFiles(self.image_paths()));
                    let _ = self.io_tx.send(crate::event::IoCommand::ResetBaseline);
                    self.notify("历史已清空");
                }
            }
        }
        if self.filter_dirty { self.rebuild_filter(); }

        if settings_changed {
            self.settings = settings.clone();
            let snapshot = settings.clone();
            let _ = self.io_tx.send(crate::event::IoCommand::Settings(snapshot.clone()));
            let _ = self.save_tx.send(SaveCommand::Settings(snapshot));
            let before: Vec<String> = self.entries.iter().filter_map(|e| match &e.content {
                ClipContent::Image { file, .. } => Some(file.clone()), _ => None,
            }).collect();
            let max = settings.max_entries;
            trim_entries(&mut self.entries, max);
            let after: Vec<String> = self.entries.iter().filter_map(|e| match &e.content {
                ClipContent::Image { file, .. } => Some(file.clone()), _ => None,
            }).collect();
            let removed: Vec<PathBuf> = before.iter().filter(|f| !after.contains(f))
                .flat_map(|f| vec![
                    self.data_dir.join("images").join(f),
                    self.data_dir.join("images").join(f.replace(".png", "_thumb.png")),
                ]).collect();
            if !removed.is_empty() {
                let _ = self.io_tx.send(crate::event::IoCommand::DeleteFiles(removed));
            }
            self.entries_dirty = true;
            self.filter_dirty = true;
        }

        if export {
            self.export_backup();
            self.notify("备份已导出到数据目录");
        }

        if self.entries_dirty {
            let _ = self.save_tx.send(SaveCommand::Entries(self.entries.clone()));
            self.entries_dirty = false;
        }
    }
}
