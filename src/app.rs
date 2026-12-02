//! 主线程独占状态 + 事件驱动 UI。每帧零克隆，过滤结果缓存，空闲不重绘。

use crate::event::{AppEvent, ControlTx, SaveCommand, SaveTx, WatcherControl};
use crate::model::{trim_entries, ClipEntry, Filter, Settings, Toast};
use eframe::egui;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};
use std::time::Instant;

#[derive(Debug)]
enum Action {
    Copy(u64),
    TogglePin(u64),
    Remove(u64),
    Clear,
}

pub struct App {
    event_rx: mpsc::Receiver<AppEvent>,
    save_tx: SaveTx,
    control_tx: ControlTx,
    visible: Arc<AtomicBool>,

    entries: Vec<ClipEntry>,
    settings: Settings,
    next_id: u64,

    query: String,
    filter: Filter,
    /// 可见条目的索引缓存，仅在查询/过滤/数据变化时重建
    filtered: Vec<usize>,
    filter_dirty: bool,

    entries_dirty: bool,
    toast: Option<Toast>,
}

impl App {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        event_rx: mpsc::Receiver<AppEvent>,
        save_tx: SaveTx,
        control_tx: ControlTx,
        visible: Arc<AtomicBool>,
        entries: Vec<ClipEntry>,
        settings: Settings,
        next_id: u64,
    ) -> Self {
        let mut app = Self {
            event_rx,
            save_tx,
            control_tx,
            visible,
            entries,
            settings,
            next_id,
            query: String::new(),
            filter: Filter::All,
            filtered: Vec::new(),
            filter_dirty: true,
            entries_dirty: false,
            toast: None,
        };
        app.rebuild_filter();
        app
    }

    fn notify(&mut self, text: impl Into<String>) {
        self.toast = Some(Toast::new(text));
    }

    fn rebuild_filter(&mut self) {
        let needle = self.query.trim().to_lowercase();
        self.filtered.clear();
        for (i, entry) in self.entries.iter().enumerate() {
            let by_filter = match self.filter {
                Filter::All => true,
                Filter::Pinned => entry.pinned,
            };
            let by_query = needle.is_empty() || entry.content.to_lowercase().contains(&needle);
            if by_filter && by_query {
                self.filtered.push(i);
            }
        }
        self.filter_dirty = false;
    }

    fn copy_entry(&mut self, id: u64) {
        let text = self
            .entries
            .iter()
            .find(|e| e.id == id)
            .map(|e| e.content.clone());
        let Some(text) = text else { return };

        // 通知监听线程忽略本次写入，避免把复制动作当成新记录。
        let _ = self.control_tx.send(WatcherControl::Ignore(text.clone()));
        match arboard::Clipboard::new() {
            Ok(mut cb) => match cb.set_text(text) {
                Ok(_) => self.notify("已复制到剪贴板"),
                Err(e) => self.notify(format!("复制失败: {e}")),
            },
            Err(e) => self.notify(format!("无法访问剪贴板: {e}")),
        }
    }

    fn handle_events(&mut self, ctx: &egui::Context) {
        while let Ok(event) = self.event_rx.try_recv() {
            match event {
                AppEvent::NewText(text) => {
                    if self.entries.first().map(|e| e.content.as_str()) == Some(text.as_str()) {
                        continue;
                    }
                    let entry = ClipEntry::new(self.next_id, text);
                    self.next_id += 1;
                    let max = self.settings.max_entries;
                    self.entries.insert(0, entry);
                    trim_entries(&mut self.entries, max);
                    self.entries_dirty = true;
                    self.filter_dirty = true;
                }
                AppEvent::ClearHistory => {
                    self.entries.clear();
                    self.entries_dirty = true;
                    self.filter_dirty = true;
                    self.notify("历史已清空");
                    ctx.request_repaint();
                }
                AppEvent::Quit => {
                    // 退出前同步落盘，确保数据不丢。
                    crate::storage::save_entries(&self.entries);
                    crate::storage::save_settings(&self.settings);
                    std::process::exit(0);
                }
            }
        }
    }
}

impl eframe::App for App {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.handle_events(ctx);
        if self.toast.as_ref().is_some_and(|t| t.until <= Instant::now()) {
            self.toast = None;
        }

        let entries = &self.entries;
        let filtered = &self.filtered;
        let query = &mut self.query;
        let settings = &mut self.settings;
        let mut filter = self.filter;
        let visible = self.visible.clone();
        let mut actions: Vec<Action> = Vec::new();
        let mut query_changed = false;
        let mut settings_changed = false;

        let toast = self.toast.as_ref().map(|t| t.text.clone()).unwrap_or_default();

        egui::CentralPanel::default().show(ctx, |ui| {
            ui.spacing_mut().item_spacing.y = 6.0;

            // ── 标题栏 ─────────────────────────────────
            ui.horizontal(|ui| {
                ui.heading("📋 剪贴板历史");
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.small_button("⬇ 隐藏到托盘").clicked() {
                        visible.store(false, Ordering::Relaxed);
                        ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false));
                    }
                    ui.small(format!("{} 条", entries.len()));
                });
            });

            // ── 搜索栏 ─────────────────────────────────
            ui.horizontal(|ui| {
                ui.label("🔍");
                let response = ui.add(
                    egui::TextEdit::singleline(query)
                        .hint_text("搜索历史内容…")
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

            // ── 过滤与操作 ─────────────────────────────
            ui.horizontal(|ui| {
                if ui.selectable_label(filter == Filter::All, "全部").clicked() {
                    filter = Filter::All;
                }
                if ui
                    .selectable_label(filter == Filter::Pinned, "📌 已固定")
                    .clicked()
                {
                    filter = Filter::Pinned;
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.small_button("🗑 清空").clicked() {
                        actions.push(Action::Clear);
                    }
                });
            });

            ui.separator();

            // ── 历史列表 ───────────────────────────────
            if filtered.is_empty() {
                ui.vertical_centered(|ui| {
                    ui.add_space(48.0);
                    ui.label("暂无记录，复制点什么试试吧");
                });
            } else {
                egui::ScrollArea::vertical()
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        for &idx in filtered.iter() {
                            let entry = &entries[idx];
                            let fill = if entry.pinned {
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
                                        let label = if entry.pinned {
                                            format!("📌 {}", entry.preview())
                                        } else {
                                            entry.preview()
                                        };
                                        let button = egui::Button::new(label).frame(false);
                                        if ui.add(button).clicked() {
                                            actions.push(Action::Copy(entry.id));
                                        }
                                        ui.with_layout(
                                            egui::Layout::right_to_left(egui::Align::Center),
                                            |ui| {
                                                if ui.small_button("✕").clicked() {
                                                    actions.push(Action::Remove(entry.id));
                                                }
                                                let pin = if entry.pinned { "📌" } else { "📍" };
                                                if ui.small_button(pin).clicked() {
                                                    actions.push(Action::TogglePin(entry.id));
                                                }
                                            },
                                        );
                                    });
                                    ui.horizontal(|ui| {
                                        ui.small(format!(
                                            "{} · {} 字符",
                                            entry.time_string(),
                                            entry.content.chars().count()
                                        ));
                                    });
                                });
                            ui.add_space(3.0);
                        }
                    });
            }

            // ── 设置 ───────────────────────────────────
            ui.collapsing("⚙ 设置", |ui| {
                ui.horizontal(|ui| {
                    ui.label("最多保留:");
                    if ui
                        .add(
                            egui::DragValue::new(&mut settings.max_entries)
                                .range(10..=5000)
                                .speed(1),
                        )
                        .changed()
                    {
                        settings_changed = true;
                    }
                    ui.label("条");
                });
                if ui
                    .checkbox(&mut settings.listen_enabled, "监听剪贴板变化")
                    .changed()
                {
                    settings_changed = true;
                }
                if ui
                    .checkbox(&mut settings.hotkey_enabled, "全局热键 Ctrl+Shift+V（重启生效）")
                    .changed()
                {
                    settings_changed = true;
                }
                if ui
                    .checkbox(&mut settings.launch_on_startup, "开机自动启动")
                    .changed()
                {
                    settings_changed = true;
                    #[cfg(windows)]
                    crate::tray::set_run_at_startup(settings.launch_on_startup);
                }
                ui.small("数据保存在 %APPDATA%\\clipboard-manager");
            });

            // ── 提示条 ─────────────────────────────────
            if !toast.is_empty() {
                ui.add_space(2.0);
                egui::Frame::NONE
                    .fill(egui::Color32::from_rgb(30, 70, 45))
                    .corner_radius(5.0)
                    .inner_margin(egui::Margin::symmetric(8, 5))
                    .show(ui, |ui| {
                        ui.colored_label(egui::Color32::from_rgb(160, 230, 180), toast);
                    });
            }
        });

        // ── 闭包结束后应用变更 ──────────────────────────
        if self.filter != filter || query_changed {
            self.filter = filter;
            self.filter_dirty = true;
        }
        if self.filter_dirty {
            self.rebuild_filter();
        }

        for action in actions {
            match action {
                Action::Copy(id) => self.copy_entry(id),
                Action::TogglePin(id) => {
                    if let Some(entry) = self.entries.iter_mut().find(|e| e.id == id) {
                        entry.pinned = !entry.pinned;
                    }
                    self.entries_dirty = true;
                    self.filter_dirty = true;
                }
                Action::Remove(id) => {
                    self.entries.retain(|e| e.id != id);
                    self.entries_dirty = true;
                    self.filter_dirty = true;
                    self.notify("已删除该条记录");
                }
                Action::Clear => {
                    self.entries.clear();
                    self.entries_dirty = true;
                    self.filter_dirty = true;
                    self.notify("历史已清空");
                }
            }
        }
        if self.filter_dirty {
            self.rebuild_filter();
        }

        if settings_changed {
            let snapshot = self.settings.clone();
            let _ = self.control_tx.send(WatcherControl::Settings(snapshot.clone()));
            let _ = self.save_tx.send(SaveCommand::Settings(snapshot));
            let max = self.settings.max_entries;
            trim_entries(&mut self.entries, max);
            self.entries_dirty = true;
            self.filter_dirty = true;
        }

        if self.entries_dirty {
            let _ = self.save_tx.send(SaveCommand::Entries(self.entries.clone()));
            self.entries_dirty = false;
        }
    }
}
