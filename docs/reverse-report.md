# 剪贴板管理器 —— 二进制逆向分析与优化报告

> **样本**：`clipboard-manager.exe` v0.2（SHA-256 `4d37e7f3…8d63`，4,587,008 B）
> **来源仓库**：`zyj999-abc/clipboard-manager`（公开），提交 `2689733`
> **分析方式**：白盒静态分析（PE 结构 / 导入表 / 节表 / 字符串 / 依赖链）+ 与真实源码交叉核对
> **结论**：程序整体质量不错（事件驱动架构、mpsc 通道、零轮询），但存在 **1 个致命功能缺陷**
（中文界面完全不可读）与若干可优化项。

## 一、样本身份

| 项 | 值 |
|---|---|
| SHA-256 | `4d37e7f357223cea12b209a4bff511a099c5885fa893eb68e5e3ac16abbe8d63` |
| MD5 | `ca6cf10096becb05ab740f0ddf8e4034` |
| 大小 | 4,587,008 B |
| 格式 | PE32+ console x86-64，10 sections，MinGW-w64（linker 2.41） |
| 构建时间 | 2026-12-02 16:59:12 UTC（= 12-03 00:59 +0800） |
| 目标三元组 | `x86_64-pc-windows-gnu` |
| 入口点 | RVA 0x1410，ImageBase 0x140000000 |
| 对应源码 | 仓库 `main` 分支提交 `2689733`（v0.2），构建于提交前 1 分钟 |

## 二、技术栈（从 cargo registry 路径字符串还原，43 个 crate）

- **GUI**：egui 0.31.1 / eframe 0.31.1 / egui_glow 0.31.1 / glow 0.16 / glutin 0.32 / winit 0.30
- **剪贴板**：arboard 3.7.0（Windows 原生 API）
- **持久化**：serde 1.0.229 + serde_json 1.0.154 + chrono 0.4.45 + dirs 5
- **图片**：image 0.25.10（已限制 `default-features = false, features = ["png"]`）+ png 0.18.1
- **字体**：ab_glyph_rasterizer 0.1.10 / ttf-parser 0.25.1 / epaint_default_fonts 0.31.1
- **无障碍**：accesskit 0.17.1 → accesskit_windows → `uiautomationcore.dll`
- **隐式依赖**：egui-winit 的 `links` 特性 → webbrowser 1.2.8 → url 2.5.9 → idna 1.1.0
  → icu_normalizer 2.4.0 + icu_collections 2.4.0（+ punycode）

## 三、体积构成

| Section | Raw size | 占比 |
|---|---|---|
| .text | 2,631,168 | 57.4% |
| .rdata | 1,837,056 | 40.0% |
| .xdata | 58,368 | 1.3% |
| .pdata | 33,280 | 0.7% |
| .idata | 13,312 | 0.3% |
| 其余 | ~12 KB | <0.3% |

`.text + .rdata` 占 **97.4%**。无 `.rsrc`、无资源、无符号表。

## 四、缺陷清单

### D1 【致命·功能性】中文界面完全不可读（豆腐块）

**证据链**：

1. 二进制内字体清单字符串只有 4 项：`Ubuntu-Light` / `NotoEmoji-Regular` /
   `emoji-icon-font` / `Hack`
2. 全文件扫描无任何 CJK 字体：`Microsoft YaHei` / `msyh` / `SimSun` / `simsun` /
   `Noto Sans SC` / `SourceHan` / `PingFang` / `Droid Sans Fallback` / `wqy`
   **命中数全部为 0**
3. 导入表中**没有** `AddFontResourceW` / `AddFontResourceExW`
4. 源码中 grep `font` / `FontData` / `default_fonts` / `msyh` / `雅黑` → **零命中**，
   即从未调用 `egui::FontDefinitions` 设置过字体
5. UI 文案确为中文（54 处 CJK 串：剪贴板管理器 / 历史 / 设置 / 清空历史 / 固定 /
   退出 / 搜索历史内容 / 导出历史备份 / 开机自动启动 …）
6. UI 里还用了 emoji（`📌` 固定标记），而 emoji 字形只存在于 NotoEmoji，
   该字体同样没有加载路径 → emoji 也渲染不出来

**机理**：egui 的 `default_fonts` 特性只内嵌 Ubuntu-Light / NotoEmoji / emoji-icon-font /
Hack，这四套字体**均无汉字字形**。egui 找不到 CJK 字体时回退到 tofu box。
程序也没有任何运行时加载系统中文字体的逻辑。

**结论**：这个 EXE 在真实 Windows 上启动后，**整个界面（标题栏、按钮、列表项）
会是一排方框**。这是本程序唯一真正致命的问题。

### D2 【中·体积】隐式引入完整 ICU 国际化数据链

**证据**：二进制内含 `icu_normalizer-2.4.0/src/lib.rs`、
`icu_collections-2.4.0/src/codepointtrie/cptrie.rs` 路径字符串与 punycode 实现；
导入表含 `SHGetKnownFolderPath` / `AssocQueryStringW` / `SetErrorInfo` / `VariantClear` /
`SafeArrayCreateVector` / `SysAllocStringLen` 等 OLE 自动化导入。

**根因**：`eframe-0.31.1/Cargo.toml` 中
`[dependencies.egui-winit] features = ["clipboard", "links"]`（且 `default-features = false`），
而 `egui-winit` 的 `links = ["webbrowser"]`。webbrowser → url → idna → ICU 整条链
**只服务于"点击链接时打开浏览器"这一个动作**，且无法从 eframe 层面关闭。

### D3 【中·体积】egui 内嵌 4 套全量字体（约 1.4 MB）

**证据**：`.rdata` 内含 NotoEmoji-Regular / Ubuntu-Light / emoji-icon-font / Hack
的完整 ttf 二进制；且 Hack 的 MIT / Bitstream Vera 许可全文也在二进制里。

### D4 【中·体积】accesskit 无障碍层

**证据**：导入表含 `uiautomationcore.dll` 的 6 个 UIA 函数
（`UiaGetReservedNotSupportedValue` / `UiaHostProviderFromHwnd` / `UiaLookupId` /
`UiaRaiseAutomationEvent` / `UiaRaiseAutomationPropertyChangedEvent` /
`UiaReturnRawElementProvider`），二进制内含 accesskit 0.17.1 / accesskit_consumer 0.26.0 /
accesskit_windows 0.24.1 的源码路径。

来源：`eframe` 的 `default` 特性包含 `accesskit`。

### D5 【低·加固】未启用 CFG（Control Flow Guard）

**证据**：`DllCharacteristics = 0x160` = DYNAMIC_BASE(0x40) | NX_COMPAT(0x100) |
HIGH_ENTROPY_VA(0x20)，CFG 位 0x4000 未置位。

### D6 【低·加固】无代码签名、无 Authenticode

无 `.rsrc`、无证书表、无版本资源（FileVersion / ProductName 等）。
用户无法验证来源，SmartScreen 会拦截。

### D7 【低·健壮性】console 子系统

`Subsystem = 3`（IMAGE_SUBSYSTEM_WINDOWS_CUI），但这是纯 GUI 程序。
无控制台时 stdout/stderr 写入失败；某些环境下会附带一个控制台窗口。

## 五、v0.2 已做对的地方（不重复优化）

核对真实源码后确认，以下项 v0.2 **已经处理好**，不应再动：

- ✅ **事件驱动剪贴板监听**：`AddClipboardFormatListener` + `WM_CLIPBOARDUPDATE`（0x031D），
  零轮询。托盘线程直接把 `egui::Context` 传进去，用 `ctx.request_repaint()` 唤醒 UI。
- ✅ **image crate 已限制**：`default-features = false, features = ["png"]`，无多余编解码器。
- ✅ **release profile 已优化**：`lto = true` + `strip = true` + `panic = "abort"`。
- ✅ **落盘已防抖**：`storage::spawn_saver()` 后台线程 300ms + 180ms 合并窗口。
- ✅ **旧格式迁移**：`LegacyEntry` 反序列化 + 迁移后立即写回新格式。
- ✅ **上限裁剪保留固定项**：`trim_entries()` 优先保留 `pinned` 条目。
- ✅ **大对象防护**：`MAX_TEXT_BYTES = 128 KB`、`MAX_IMAGE_PIXELS = 3200 万`。
- ✅ **图片文件按内容 hash 命名**，天然去重；孤儿图片启动时清理。
- ✅ **纹理 LRU 缓存**：`MAX_CACHED_TEXTURES = 60`，避免重复解码。

## 六、优化执行结果

| 指标 | 原 v0.2 | 优化版 v0.3 | 变化 |
|---|---|---|---|
| 文件大小 | 4,587,008 B | **3,279,872 B** | **-1,307,136 B（-28.5%）** |
| .text | 2,631,168 | 2,065,408 | -565,760（-21.5%） |
| .rdata | 1,837,056 | 1,114,624 | -722,432（-39.3%） |
| .pdata | 33,280 | 27,648 | -16.9% |
| .idata | 13,312 | 11,776 | -11.5% |
| 导入函数数 | 306 | 281 | **-34** |
| 子系统 | 3 (Console) | **2 (GUI)** | 修正 |
| 中文字形 | **无** | 系统字体 + 内嵌子集 | **修复** |
| ICU / url / idna 链 | 有 | **完全移除** | — |
| accesskit / uiautomationcore | 有 | **完全移除** | — |
| 中文 UI 文案 | 46 处 | 46 处 | **零损失** |
| 行为规格关键串 | — | 26/26 | **零损失** |

> 体积净减 1.3 MB 的同时**新增了 827 KB 的中文字体**，即：不修 D1 的话体积还能再降 827 KB，
> 但界面依然全是方框。这里的取舍是主动的 —— 修好中文比省 800 KB 重要。

### 实施的 5 项改动

**O1 · 中文字体（src/font.rs，新增）**

两层方案，缺一不可：

1. **运行时加载系统中文字体**：探测 `%WINDIR%\Fonts` 下 8 个候选
   （msyh.ttc → msyhl.ttc → simhei.ttf → simsun.ttc → Deng.ttf →
   NotoSansSC-Regular.otf → NotoSansCJK-Regular.ttc → SourceHanSansSC-Regular.otf）。
   零体积成本，且能显示用户复制的**任意**汉字。
2. **内嵌中文子集兜底**：wqy-microhei 按 GB2312 一级汉字全集（3755 字）+ ASCII +
   常用标点 + 本程序 UI 字符集（139 字）子集化 → **3,987 字符 / 704,836 B**。

为什么不能只做子集：剪贴板管理器的核心价值是**显示用户复制的任意内容**。
只内嵌 3,987 字的话，用户复制一段生僻字较多的文本又会变豆腐块 —— 只是把缺陷换了个位置。
两层方案同时保证「UI 一定可读」和「用户内容尽量可读」。

**O2 · 移除 webbrowser → ICU 链（vendor/egui-winit + `[patch.crates-io]`）**

把 egui-winit 0.31.1 vendor 进仓库，移除其 `webbrowser` 依赖，
`open_url_in_browser` 改为直接调用 Win32 `ShellExecuteW`（由系统做 URL 分派与
默认浏览器选择），同时保留 `links` 特性名以满足 eframe 的 feature 约束。
连带移除 url / idna / icu_normalizer / icu_collections / percent-encoding /
unicode-segmentation / punycode 整条链。

**O3 · 关闭 egui `default_fonts`，改用子集字体**

`egui = { version = "0.31", default-features = false }`，
自带 4 套子集字体替代 egui 全量字体：

| 字体 | egui 全量 | 子集后 | 覆盖内容 |
|---|---|---|---|
| Ubuntu-Light | 361,676 | 19,494 | 拉丁 + 常用符号 |
| Hack | 309,408 | 36,326 | 拉丁 + 常用符号 |
| emoji-icon-font | 317,864 | 25,564 | PUA 0xE600-0xE636 全保留 + 符号 |
| NotoEmoji-Regular | 418,804 | 41,532 | 101 个常用 emoji |
| **合计** | **1,407,752** | **122,916** | |

另外把 wqy-microhei 子集（704,836 B）作为中文兜底一并内嵌。

**O4 · 关闭 accesskit**

`eframe = { version = "0.31", default-features = false, features = ["glow"] }`，
移除整个 `uiautomationcore.dll` 依赖（6 个 UIA 导入）。

**O5 · GUI 子系统 + codegen-units=1**

- `src/main.rs` 顶部加 `#![windows_subsystem = "windows"]`
- release profile 补 `codegen-units = 1`（原版缺，跨 crate 内联不完整）

## 七、已知缺口（本次未做，附理由）

| 项 | 理由 |
|---|---|
| **CFG 未启用** | MinGW 工具链不支持 `-C control-flow-guard`，需换 MSVC/LLVM 工具链重新构建 |
| **无 Authenticode 签名** | 需要证书，超出本次范围 |
| **无 .rsrc / 版本资源 / 应用图标** | 与原版同级；建议后续用 `winres` 或 `embed-resource` 补齐，顺带可签名 |
| **托盘图标仍是系统默认** | 与原版同级（`IDI_APPLICATION`） |

## 八、验证方法

```bash
# 环境（Debian 12）
apt-get install -y gcc-mingw-w64-x86-64-posix binutils-mingw-w64-x86-64 fonttools python3-pil
export RUSTUP_HOME=/opt/rustup CARGO_HOME=/opt/cargo PATH=/opt/cargo/bin:$PATH
curl -sSf https://mirrors.ustc.edu.cn/rust-static/rustup/dist/x86_64-unknown-linux-gnu/rustup-init -o /tmp/rustup-init
RUSTUP_DIST_SERVER=https://mirrors.ustc.edu.cn/rust-static \
RUSTUP_UPDATE_ROOT=https://mirrors.ustc.edu.cn/rust-static/rustup \
  /tmp/rustup-init -y --profile minimal --default-toolchain stable --no-modify-path
rustup target add x86_64-pc-windows-gnu

# 构建
cargo build --release --target x86_64-pc-windows-gnu
# 产物：target/x86_64-pc-windows-gnu/release/clipboard-manager.exe
```

验证点：

1. **体积**：对比原版与优化版的 PE section 表
2. **依赖标记**：二进制中 `icu_normalizer` / `url-2.` / `idna-` / `webbrowser` /
   `uiautomationcore` / `epaint_default_fonts` 全部应查不到
3. **导入表**：UIA 函数、OLE 自动化函数应消失；`ShellExecuteW` 应出现
4. **子系统**：应为 2（GUI）
5. **字体覆盖**：用 fontTools 校验子集 cmap 覆盖程序全部 UI 汉字
6. **行为规格**：61 项 UI 文案 / 数据路径 / serde 字段 / 注册表键 / 托盘类名 /
   热键文本 / 时间格式 / 日志前缀，逐项在二进制中检索确认

## 九、目录结构

```
clipboard-manager/
├── Cargo.toml              # 依赖与 release profile 优化
├── src/
│   ├── main.rs             # + GUI 子系统 + 安装字体
│   ├── font.rs             # 新增：中文字体方案
│   ├── app.rs              # 主线程状态与 UI（未改动逻辑）
│   ├── clipboard.rs        # I/O 线程（未改动）
│   ├── event.rs            # 线程间通信（未改动）
│   ├── model.rs            # 数据模型（未改动）
│   ├── storage.rs          # 持久化（未改动）
│   └── tray.rs             # Win32 消息线程（未改动）
├── assets/                 # 5 套子集字体（827 KB）
├── vendor/egui-winit/      # 去 webbrowser 的 egui-winit
└── docs/reverse-report.md  # 本报告
```