//! 字体配置：解决中文（及 emoji）显示为方框的问题。
//!
//! 背景：egui 的 `default_fonts` 只内嵌 Ubuntu-Light / NotoEmoji / emoji-icon-font / Hack，
//! 这几套字体**都不含汉字字形**。程序 UI 全是中文（"剪贴板管理器" / "历史" / "设置" …），
//! 因此在真实 Windows 上会整体渲染成方框（tofu）。
//!
//! 解决方式（两层，缺一不可）：
//!
//! 1. **运行时加载系统中文字体**：探测 `%WINDIR%\Fonts` 下的常见中文字体
//!    （msyh.ttc / simhei.ttf / simsun.ttc / NotoSansSC …），零体积成本，
//!    且能显示用户复制的**任意**汉字；
//! 2. **内嵌中文子集兜底**：内嵌 wqy-microhei 的 GB2312 一级汉字子集
//!    （3987 字），系统无中文字体时仍然不豆腐块。
//!
//! 同时把 egui 的 `default_fonts` 换成自带的子集字体
//! （Ubuntu-Light / Hack / emoji-icon / NotoEmoji 共约 120 KB，
//! 对比 egui 默认全量约 1.4 MB）。

use eframe::egui;

/// 内嵌中文字体（GB2312 一级汉字全集 + ASCII + 常用标点 + 本程序 UI 用字，3987 字）。
static CJK_SUBSET: &[u8] = include_bytes!("../assets/cjk_subset.ttf");
/// 内嵌比例字体子集（拉丁 + 常用符号）。
static UBUNTU_LIGHT: &[u8] = include_bytes!("../assets/ubuntu_light_subset.ttf");
/// 内嵌等宽字体子集（拉丁 + 常用符号）。
static HACK: &[u8] = include_bytes!("../assets/hack_subset.ttf");
/// 内嵌 egui 私有区图标（折叠箭头等 UI 图标）。
static EMOJI_ICONS: &[u8] = include_bytes!("../assets/emoji_icon_subset.ttf");
/// 内嵌常用 emoji 子集（📌 等 UI 图标与常见符号）。
static NOTO_EMOJI: &[u8] = include_bytes!("../assets/noto_emoji_subset.ttf");

/// 系统中文字体候选（按优先级）。
#[cfg(windows)]
const CJK_FONT_CANDIDATES: &[&str] = &[
    "msyh.ttc",
    "msyhl.ttc",
    "simhei.ttf",
    "simsun.ttc",
    "Deng.ttf",
    "NotoSansSC-Regular.otf",
    "NotoSansCJK-Regular.ttc",
    "SourceHanSansSC-Regular.otf",
];

/// 系统 emoji 字体候选（按优先级）。
#[cfg(windows)]
const EMOJI_FONT_CANDIDATES: &[&str] = &["seguiemj.ttf", "NotoColorEmoji.ttf"];

/// 系统字体目录。
#[cfg(windows)]
fn windows_fonts_dir() -> std::path::PathBuf {
    let base = std::env::var("WINDIR").unwrap_or_else(|_| "C:\\Windows".to_string());
    std::path::PathBuf::from(base).join("Fonts")
}

/// 从候选列表中加载第一个存在的字体文件。
#[cfg(windows)]
fn load_first_font(candidates: &[&str]) -> Option<Vec<u8>> {
    let dir = windows_fonts_dir();
    for name in candidates {
        if let Ok(bytes) = std::fs::read(dir.join(name)) {
            if bytes.len() > 1000 {
                return Some(bytes);
            }
        }
    }
    None
}

/// 安装字体。
///
/// 字体链顺序：系统 CJK → 内嵌中文子集 → 内嵌拉丁 → 图标 → emoji。
/// 这样既保证 UI 一定可读，也能尽量显示用户复制的任意内容。
pub fn install(ctx: &egui::Context) {
    let mut fonts = egui::FontDefinitions::default();

    fonts.font_data.insert(
        "ubuntu_light".to_owned(),
        egui::FontData::from_static(UBUNTU_LIGHT).into(),
    );
    fonts.font_data.insert("hack".to_owned(), egui::FontData::from_static(HACK).into());
    fonts.font_data.insert(
        "emoji_icons".to_owned(),
        egui::FontData::from_static(EMOJI_ICONS).into(),
    );
    fonts.font_data.insert(
        "noto_emoji".to_owned(),
        egui::FontData::from_static(NOTO_EMOJI).into(),
    );
    fonts.font_data.insert(
        "cjk_ui".to_owned(),
        egui::FontData::from_static(CJK_SUBSET).into(),
    );

    let mut proportional: Vec<String> = Vec::new();
    let mut monospace: Vec<String> = Vec::new();

    // 系统 CJK 字体：优先，覆盖用户粘贴的任意汉字。
    #[cfg(windows)]
    if let Some(bytes) = load_first_font(CJK_FONT_CANDIDATES) {
        fonts.font_data.insert(
            "cjk_system".to_owned(),
            egui::FontData::from_owned(bytes).into(),
        );
        proportional.push("cjk_system".to_owned());
        monospace.push("cjk_system".to_owned());
    }

    proportional.push("cjk_ui".to_owned());
    monospace.push("cjk_ui".to_owned());
    proportional.push("ubuntu_light".to_owned());
    monospace.push("hack".to_owned());
    // egui 0.31 没有 Symbols 家族，图标与 emoji 并入字体链尾。
    proportional.push("emoji_icons".to_owned());
    monospace.push("emoji_icons".to_owned());
    proportional.push("noto_emoji".to_owned());
    monospace.push("noto_emoji".to_owned());

    // 系统 emoji 字体：覆盖用户粘贴的任意 emoji。
    #[cfg(windows)]
    if let Some(bytes) = load_first_font(EMOJI_FONT_CANDIDATES) {
        fonts.font_data.insert(
            "emoji_system".to_owned(),
            egui::FontData::from_owned(bytes).into(),
        );
        proportional.push("emoji_system".to_owned());
        monospace.push("emoji_system".to_owned());
    }

    fonts
        .families
        .entry(egui::FontFamily::Proportional)
        .or_default()
        .extend(proportional);
    fonts
        .families
        .entry(egui::FontFamily::Monospace)
        .or_default()
        .extend(monospace);

    ctx.set_fonts(fonts);
}
