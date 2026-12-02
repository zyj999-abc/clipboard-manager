//! I/O 线程：独占剪贴板读写，图片编码与缩略图生成，所有耗时操作都在此线程完成。

use crate::event::{AppEvent, EventTx, IoCommand, IoRx};
use crate::model::{Settings, MAX_IMAGE_PIXELS, MAX_TEXT_BYTES, THUMB_MAX_EDGE};
use crate::storage::images_dir;
use arboard::{Clipboard, ImageData};
use image::codecs::png::{CompressionType, FilterType as PngFilter, PngEncoder};
use image::{ImageBuffer, Rgba, RgbaImage};
use std::collections::HashMap;
use std::path::{Path, PathBuf};

/// FNV-1a 64 位哈希，用于图片去重。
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
fn encode_png(img: &RgbaImage) -> Result<Vec<u8>, image::ImageError> {
    let mut buf = Vec::with_capacity(img.len().min(1 << 20));
    let encoder = PngEncoder::new_with_quality(&mut buf, CompressionType::Fast, PngFilter::Adaptive);
    img.write_with_encoder(encoder)?;
    Ok(buf)
}

/// 生成最长边为 THUMB_MAX_EDGE 的缩略图 PNG 字节。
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

pub fn spawn_io_thread(rx: IoRx, app_tx: EventTx, settings: Settings) {
    std::thread::spawn(move || {
        let mut settings = settings;
        let mut clipboard = match Clipboard::new() {
            Ok(cb) => cb,
            Err(e) => {
                let _ = app_tx.send(AppEvent::Notify(format!("剪贴板初始化失败: {e}")));
                return;
            }
        };

        // 启动基线：读取当前剪贴板内容，避免把启动前已存在的内容记录为"新"。
        let mut last_text: Option<String> =
            clipboard.get_text().ok().filter(|t| !t.is_empty() && t.len() <= MAX_TEXT_BYTES);
        let mut last_image_hash: Option<u64> = clipboard
            .get_image()
            .ok()
            .filter(|img| img.width > 0 && img.height > 0
                && img.width as u32 * img.height as u32 <= MAX_IMAGE_PIXELS)
            .map(|img| image_hash(img.width as u32, img.height as u32, &img.bytes));

        let mut saved_files: HashMap<String, PathBuf> = HashMap::new();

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
                        &mut saved_files,
                        &app_tx,
                    );
                }
                IoCommand::CopyText(text) => {
                    if let Err(e) = clipboard.set_text(text) {
                        let _ = app_tx.send(AppEvent::Notify(format!("写入剪贴板失败: {e}")));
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
                        if let Err(e) = clipboard.set_image(image) {
                            let _ = app_tx.send(AppEvent::Notify(format!("写入图片失败: {e}")));
                        }
                        // 回读建立精确基线：图片经 DIB 往返后字节可能变化
                        last_image_hash = clipboard.get_image().ok()
                            .filter(|img| img.width > 0 && img.height > 0)
                            .map(|img| image_hash(img.width as u32, img.height as u32, &img.bytes));
                        last_text = None;
                    } else {
                        let _ = app_tx.send(AppEvent::Notify("图片文件已损坏，无法复制".into()));
                    }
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
                    let keys: Vec<String> = saved_files
                        .iter()
                        .filter(|(_, p)| files.contains(p))
                        .map(|(k, _)| k.clone())
                        .collect();
                    for key in keys {
                        saved_files.remove(&key);
                    }
                }
                IoCommand::Shutdown => break,
            }
        }
    });
}

/// 读取剪贴板并处理新内容。
fn probe_clipboard(
    clipboard: &mut Clipboard,
    settings: &Settings,
    last_text: &mut Option<String>,
    last_image_hash: &mut Option<u64>,
    saved_files: &mut HashMap<String, PathBuf>,
    app_tx: &EventTx,
) {
    // Windows 剪贴板同一时刻只有一种"主要格式"，先尝试图片，再尝试文本。
    let image = if settings.capture_images {
        clipboard.get_image().ok().filter(|img| {
            img.width as u32 * img.height as u32 <= MAX_IMAGE_PIXELS
                && img.width > 0
                && img.height > 0
        })
    } else {
        None
    };

    let text = clipboard
        .get_text()
        .ok()
        .filter(|t| !t.is_empty() && t.len() <= MAX_TEXT_BYTES);

    if let Some(img) = image {
        let hash = image_hash(img.width as u32, img.height as u32, &img.bytes);
        if *last_image_hash == Some(hash) {
            return; // 重复图片
        }
        *last_image_hash = Some(hash);
        *last_text = text.clone(); // 抑制伴随文本被当作新记录

        let rgba = match RgbaImage::from_raw(img.width as u32, img.height as u32, img.bytes.to_vec()) {
            Some(v) => v,
            None => return,
        };
        let (w, h) = (rgba.width(), rgba.height());

        let png = match encode_png(&rgba) {
            Ok(v) => v,
            Err(e) => {
                let _ = app_tx.send(AppEvent::Notify(format!("图片编码失败: {e}")));
                return;
            }
        };
        let thumb = match encode_thumb(&rgba) {
            Ok(v) => v,
            Err(e) => {
                let _ = app_tx.send(AppEvent::Notify(format!("缩略图生成失败: {e}")));
                return;
            }
        };

        let name = format!("{:016x}.png", hash);
        let thumb_name = format!("{:016x}_thumb.png", hash);
        let dir = images_dir();
        let file_path = dir.join(&name);
        let thumb_path = dir.join(&thumb_name);

        if let Err(e) = std::fs::write(&file_path, &png) {
            let _ = app_tx.send(AppEvent::Notify(format!("保存图片失败: {e}")));
            return;
        }
        if let Err(e) = std::fs::write(&thumb_path, &thumb) {
            let _ = std::fs::remove_file(&file_path);
            let _ = app_tx.send(AppEvent::Notify(format!("保存缩略图失败: {e}")));
            return;
        }
        saved_files.insert(name.clone(), file_path.clone());
        saved_files.insert(thumb_name.clone(), thumb_path.clone());

        let _ = app_tx.send(AppEvent::NewImage {
            file: name,
            thumb: thumb_name,
            width: w,
            height: h,
            bytes: png.len() as u64,
        });
    } else if let Some(text) = text {
        if last_text.as_deref() == Some(text.as_str()) {
            return;
        }
        *last_text = Some(text.clone());
        *last_image_hash = None;
        let _ = app_tx.send(AppEvent::NewText(text));
    }
}
