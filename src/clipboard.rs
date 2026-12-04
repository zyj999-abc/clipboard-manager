//! I/O 线程：独占剪贴板读写，图片编码、缩略图生成与预览解码。
//!
//! 所有耗时操作（读剪贴板、PNG 编码、原图解码降采样、写回剪贴板、模拟粘贴）
//! 都在这个线程完成，主线程只接收结果，因此 UI 不会因大图片而卡顿。
//!
//! 关键点：主线程的 `update()` 只在有重绘请求或输入事件时才执行，而后台事件
//! （新内容、预览解码完成、错误提示）是唯一的状态来源。因此每条事件发出后都必须
//! 请求一次重绘，否则窗口隐藏到托盘时新内容永远不会被处理。发送统一走 [`Emitter`]。

use crate::event::{AppEvent, EventTx, IoCommand, IoRx};
use crate::model::{truncate_text, Settings, MAX_IMAGE_PIXELS, PREVIEW_MAX_EDGE, THUMB_MAX_EDGE};
use crate::storage::images_dir;
use arboard::{Clipboard, ImageData};
use eframe::egui;
use image::codecs::png::{CompressionType, FilterType as PngFilter, PngEncoder};
use image::{ImageBuffer, Rgba, RgbaImage};
use std::path::Path;

/// 事件发送器：发出事件后立即请求重绘，确保主线程被唤醒。
struct Emitter<'a> {
    tx: &'a EventTx,
    ctx: &'a egui::Context,
}

impl Emitter<'_> {
    fn send(&self, event: AppEvent) {
        let _ = self.tx.send(event);
        self.ctx.request_repaint();
    }

    fn notify(&self, text: impl Into<String>) {
        let text = text.into();
        crate::storage::log(&text);
        self.send(AppEvent::Notify(text));
    }
}

/// FNV-1a 64 位哈希，用于图片去重。
///
/// 对全部字节计算（含长度与尺寸），确保任何像素改动都能被识别，避免误判重复而漏记。
/// 在独立 I/O 线程执行，128MB 级数据耗时约几十毫秒，不影响 UI。
fn image_hash(width: u32, height: u32, bytes: &[u8]) -> u64 {
    let mut hash = 0xcbf29ce484222325u64;
    let prime = 0x100000001b3u64;
    for v in [width as u64, height as u64, bytes.len() as u64] {
        hash ^= v;
        hash = hash.wrapping_mul(prime);
    }
    for &b in bytes {
        hash ^= b as u64;
        hash = hash.wrapping_mul(prime);
    }
    hash
}

/// 把 RGBA 字节编码为 PNG，返回文件字节。
///
/// 选用 Fast 压缩 + Sub 滤波器：相比 Adaptive 滤波快数倍，体积仅略大，
/// 对于"复制后立刻要看到结果"的场景速度优先。
fn encode_png(img: &RgbaImage) -> Result<Vec<u8>, image::ImageError> {
    let mut buf = Vec::with_capacity(img.len().min(1 << 20));
    let encoder = PngEncoder::new_with_quality(&mut buf, CompressionType::Fast, PngFilter::Sub);
    img.write_with_encoder(encoder)?;
    Ok(buf)
}

/// 生成最长边为 [`THUMB_MAX_EDGE`] 的缩略图 PNG 字节。
fn encode_thumb(img: &RgbaImage) -> Result<Vec<u8>, image::ImageError> {
    let (w, h) = (img.width(), img.height());
    let scale = (THUMB_MAX_EDGE as f32 / w.max(h) as f32).min(1.0);
    let tw = (w as f32 * scale).round().max(1.0) as u32;
    let th = (h as f32 * scale).round().max(1.0) as u32;
    let thumb: ImageBuffer<Rgba<u8>, Vec<u8>> =
        image::imageops::resize(img, tw, th, image::imageops::FilterType::Triangle);
    encode_png(&thumb)
}

/// 从 PNG 文件解码为 RGBA（用于写回剪贴板）。
fn decode_png(path: &Path) -> Option<(u32, u32, Vec<u8>)> {
    let dynamic = image::open(path).ok()?;
    let rgba = dynamic.to_rgba8();
    Some((rgba.width(), rgba.height(), rgba.into_raw()))
}

/// 解码原图并降采样到 [`PREVIEW_MAX_EDGE`]，供预览窗口使用。
///
/// 32MP 原图直接上传纹理要占 128MB 显存且解码耗时数百毫秒；
/// 降采样到 2048 边后显存降到约 16MB，主线程只做一次上传。
fn decode_preview(path: &Path) -> Option<(u32, u32, Vec<u8>)> {
    let dynamic = image::open(path).ok()?;
    let rgba = dynamic.to_rgba8();
    let (w, h) = (rgba.width(), rgba.height());
    let scale = (PREVIEW_MAX_EDGE as f32 / w.max(h) as f32).min(1.0);
    if scale >= 1.0 {
        return Some((w, h, rgba.into_raw()));
    }
    let tw = (w as f32 * scale).round().max(1.0) as u32;
    let th = (h as f32 * scale).round().max(1.0) as u32;
    let small = image::imageops::resize(&rgba, tw, th, image::imageops::FilterType::Triangle);
    Some((tw, th, small.into_raw()))
}

pub fn spawn_io_thread(rx: IoRx, app_tx: EventTx, settings: Settings, ctx: egui::Context) {
    std::thread::spawn(move || {
        let emit = Emitter { tx: &app_tx, ctx: &ctx };
        let mut settings = settings;
        let mut clipboard = match Clipboard::new() {
            Ok(cb) => cb,
            Err(e) => {
                emit.notify(format!("剪贴板初始化失败: {e}"));
                return;
            }
        };

        // 启动基线：读取当前剪贴板内容，避免把启动前已存在的内容记录为"新"。
        let mut last_text: Option<String> = clipboard.get_text().ok().filter(|t| !t.is_empty());
        let mut last_image_hash: Option<u64> = clipboard
            .get_image()
            .ok()
            .filter(|img| {
                img.width > 0
                    && img.height > 0
                    && img.width as u32 * img.height as u32 <= MAX_IMAGE_PIXELS
            })
            .map(|img| image_hash(img.width as u32, img.height as u32, &img.bytes));

        // 上一次"写回剪贴板"是否成功。粘贴命令依赖它：写入失败时必须放弃粘贴，
        // 否则会把剪贴板里残留的旧内容粘到目标窗口，用户会误以为粘贴成功。
        let mut last_write_ok = true;

        loop {
            let command = match rx.recv() {
                Ok(c) => c,
                Err(_) => break,
            };
            match command {
                IoCommand::Probe => {
                    if !settings.listen_enabled {
                        continue;
                    }
                    probe_clipboard(
                        &mut clipboard,
                        &settings,
                        &mut last_text,
                        &mut last_image_hash,
                        &emit,
                    );
                }
                IoCommand::CopyText(text) => {
                    match clipboard.set_text(text) {
                        Ok(()) => last_write_ok = true,
                        Err(e) => {
                            last_write_ok = false;
                            emit.notify(format!("写入剪贴板失败: {e}"));
                        }
                    }
                    // 回读建立精确基线：Windows 可能改写文本编码/换行，避免自身写入被误记录
                    last_text = clipboard.get_text().ok().filter(|t| !t.is_empty());
                    last_image_hash = None;
                }
                IoCommand::CopyImage(path) => {
                    if let Some((w, h, bytes)) = decode_png(&path) {
                        let image = ImageData {
                            width: w as usize,
                            height: h as usize,
                            bytes: std::borrow::Cow::Owned(bytes),
                        };
                        match clipboard.set_image(image) {
                            Ok(()) => last_write_ok = true,
                            Err(e) => {
                                last_write_ok = false;
                                emit.notify(format!("写入图片失败: {e}"));
                            }
                        }
                        // 回读建立精确基线：图片经 DIB 往返后字节可能变化
                        last_image_hash = clipboard
                            .get_image()
                            .ok()
                            .filter(|img| img.width > 0 && img.height > 0)
                            .map(|img| image_hash(img.width as u32, img.height as u32, &img.bytes));
                        last_text = None;
                    } else {
                        last_write_ok = false;
                        crate::storage::log(&format!("图片文件损坏，无法复制: {}", path.display()));
                        emit.send(AppEvent::Notify("图片文件已损坏，无法复制".into()));
                    }
                }
                IoCommand::LoadPreview { id, path } => match decode_preview(&path) {
                    Some((width, height, rgba)) => {
                        emit.send(AppEvent::PreviewReady { id, width, height, rgba });
                    }
                    None => {
                        crate::storage::log(&format!("预览解码失败: {}", path.display()));
                        emit.send(AppEvent::PreviewFailed { id });
                    }
                },
                IoCommand::PasteToWindow(hwnd) => {
                    if !last_write_ok {
                        crate::storage::log("上一次写入剪贴板失败，已取消模拟粘贴");
                        emit.send(AppEvent::Notify("复制失败，已取消粘贴".into()));
                        continue;
                    }
                    #[cfg(windows)]
                    crate::tray::paste_to_window(hwnd);
                    #[cfg(not(windows))]
                    let _ = hwnd;
                }
                IoCommand::ResetBaseline => {
                    last_text = None;
                    last_image_hash = None;
                }
                IoCommand::Settings(new_settings) => {
                    settings = new_settings;
                }
                IoCommand::DeleteFiles(files) => {
                    crate::storage::delete_image_files(&files);
                }
                IoCommand::Shutdown => break,
            }
        }
        crate::storage::log("I/O 线程已退出");
    });
}

/// 读取剪贴板并处理新内容。
///
/// 剪贴板可能同时携带文本与图片（例如从 Word / 浏览器复制富文本），两种内容都
/// 记录为独立条目，不让任何一种被静默丢弃。发送顺序是先文本后图片，
/// 这样图片条目最终位于列表顶部。
fn probe_clipboard(
    clipboard: &mut Clipboard,
    settings: &Settings,
    last_text: &mut Option<String>,
    last_image_hash: &mut Option<u64>,
    emit: &Emitter,
) {
    let text = clipboard.get_text().ok().filter(|t| !t.is_empty());

    let image = if settings.capture_images {
        clipboard.get_image().ok().filter(|img| {
            img.width > 0
                && img.height > 0
                && img.width as u32 * img.height as u32 <= MAX_IMAGE_PIXELS
        })
    } else {
        None
    };

    // —— 文本 ——
    if let Some(raw) = text {
        // 基线用原文比较：截断后的文本与原文不同，用原文做基线才不会重复触发
        if last_text.as_deref() != Some(raw.as_str()) {
            let (text, truncated) = truncate_text(raw.clone());
            *last_text = Some(raw);
            emit.send(AppEvent::NewText { text, truncated });
        }
    }

    // —— 图片 ——
    let Some(img) = image else { return };
    let hash = image_hash(img.width as u32, img.height as u32, &img.bytes);
    if *last_image_hash == Some(hash) {
        return; // 重复图片
    }
    *last_image_hash = Some(hash);

    let rgba = match RgbaImage::from_raw(img.width as u32, img.height as u32, img.bytes.to_vec()) {
        Some(v) => v,
        None => return,
    };
    let (w, h) = (rgba.width(), rgba.height());

    let png = match encode_png(&rgba) {
        Ok(v) => v,
        Err(e) => {
            emit.notify(format!("图片编码失败: {e}"));
            return;
        }
    };
    let thumb = match encode_thumb(&rgba) {
        Ok(v) => v,
        Err(e) => {
            emit.notify(format!("缩略图生成失败: {e}"));
            return;
        }
    };

    let name = format!("{:016x}.png", hash);
    let thumb_name = format!("{:016x}_thumb.png", hash);
    let dir = images_dir();
    let file_path = dir.join(&name);
    let thumb_path = dir.join(&thumb_name);

    if let Err(e) = std::fs::write(&file_path, &png) {
        emit.notify(format!("保存图片失败: {e}"));
        return;
    }
    if let Err(e) = std::fs::write(&thumb_path, &thumb) {
        let _ = std::fs::remove_file(&file_path);
        emit.notify(format!("保存缩略图失败: {e}"));
        return;
    }

    emit.send(AppEvent::NewImage {
        file: name,
        thumb: thumb_name,
        width: w,
        height: h,
        bytes: png.len() as u64,
    });
}
