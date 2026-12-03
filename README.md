# Clipboard Manager（Rust 版剪贴板管理器）

一个用 Rust 编写的 **Windows 图形界面剪贴板管理器**。后台常驻，自动记录复制过的**文本和图片**，随时搜索并一键恢复。

## 功能

### 历史记录
- **文本**：自动记录复制的文本（去重、忽略空内容与超大文本）
- **图片**：自动记录复制的图片，以 PNG 保存到本地，列表显示缩略图，双击可预览大图并一键复制回剪贴板
- **搜索**：文本按内容、图片按尺寸关键字搜索
- **过滤**：全部 / 仅文本 / 仅图片 / 已固定
- **固定**：📌 固定重要条目（裁剪时优先保留）
- **删除**：单条删除、一键清空（自动清理对应图片文件）
- **导出**：一键导出历史备份 JSON 到数据目录

### 系统
- **系统托盘**：点"⬇ 隐藏到托盘"常驻后台；双击图标或 `Ctrl+Shift+V` 唤起/隐藏；右键菜单退出
- **开机自启**：设置里一键开关（写注册表 Run 项，带 `--minimized` 静默启动）
- **本地持久化**：历史与设置以 JSON 保存到 `%APPDATA%\clipboard-manager\`，图片在同级 `images\` 目录

## 架构与性能设计

针对"低消耗、低内存、快响应"做的架构设计：

| 优化点 | 做法 | 收益 |
| --- | --- | --- |
| 状态模型 | 主线程独占权威状态，UI 借用本地副本 | 每帧**零克隆共享状态**、无锁竞争 |
| 线程通信 | `mpsc` channel 事件总线替代全局 `Mutex` | 线程互不阻塞 |
| 剪贴板监听 | `AddClipboardFormatListener` **事件驱动**，零轮询 | 空闲 **0 CPU** |
| 图片处理 | 独立 I/O 线程编码 PNG + 生成缩略图 | 大图处理不卡 UI |
| 纹理缓存 | 缩略图 LRU 缓存（上限 60 张）+ 预览纹理单一持有 | 显存占用可控 |
| 重绘策略 | 响应式 `request_repaint`，无定时空转 | 空闲不耗电 |
| 磁盘 IO | 独立保存线程 + 防抖合并 | 连续复制只写一次盘 |
| 图片去重 | 完整 FNV-1a 哈希 + 内容命名文件 | 精确识别重复图片 |
| 内存上限 | 文本 128KB、图片 32MP、历史条数上限 | 占用稳定可控 |

数据流：

```
Win32 消息线程 ──Probe──▶ I/O 线程 ──NewText/NewImage──▶ 主线程 App(独占状态)
  (托盘/热键/剪贴板事件)    (读写剪贴板/图片编码)              │
                                    ▲── Settings/Copy/Reset ────┤
                                                              └──SaveCommand──▶ 保存线程(防抖) ──▶ JSON
```

## 中文字体（重要）

egui 自带的默认字体（Ubuntu-Light / NotoEmoji / emoji-icon-font / Hack）**都不含汉字字形**，
若不做处理，本程序的中文界面会整体显示为方框（tofu）。

`src/font.rs` 用两层方案解决：

1. **运行时加载系统中文字体** —— 探测 `%WINDIR%\Fonts` 下的常见中文字体
   （`msyh.ttc` / `simhei.ttf` / `simsun.ttc` / `NotoSansSC` …），零体积成本，
   且能显示用户复制的**任意**汉字；
2. **内嵌中文子集兜底** —— 内嵌 wqy-microhei 的 GB2312 一级汉字子集（3987 字），
   系统没有中文字体时仍然不豆腐块。

同时把 egui 的 `default_fonts` 换成 4 套子集字体（Ubuntu-Light / Hack / emoji-icon / NotoEmoji），
比 egui 默认全量省约 1.28 MB。

## 技术栈

| 用途 | 库 |
| --- | --- |
| GUI | `eframe` / `egui` 0.31（关闭默认字体与 accesskit，改用自带子集字体） |
| 剪贴板读写 | `arboard` 3 |
| 图片编解码 | `image` 0.25（PNG，Fast 压缩） |
| 系统托盘 / 热键 / 剪贴板监听 / 注册表 | `windows-sys` 0.59（原生 Win32 API） |
| 序列化 / 时间 / 路径 | `serde_json` / `chrono` / `dirs` |
| 打开链接 | Win32 `ShellExecuteW`（`vendor/egui-winit` 去掉了 `webbrowser` 依赖） |

## 构建

在 Windows 上（需 [Rust](https://rustup.rs/) 与 MSVC Build Tools）：

```powershell
cd clipboard-manager
cargo build --release
```

产物在 `target\release\clipboard-manager.exe`。也可运行 `build.ps1` 自动复制到项目根目录。

Linux 交叉编译（已验证）：

```bash
sudo apt install gcc-mingw-w64-x86-64
rustup target add x86_64-pc-windows-gnu
cargo build --release --target x86_64-pc-windows-gnu
```

## 使用说明

1. 启动后正常复制文本或图片，历史自动出现在列表顶部（最新在上）。
2. 点击条目 → 内容写回剪贴板，可直接 `Ctrl+V` 粘贴。
3. 图片条目点"🔍 预览"查看大图、复制图片。
4. 点 📍 固定、点 📌 取消固定；固定条目超出上限时不会被清理。
5. 右上角"⬇ 隐藏到托盘"只是隐藏窗口；彻底退出请用托盘右键菜单"退出"。
6. `Ctrl+Shift+V` 随时唤起/隐藏窗口。
7. 设置中可调整保留上限、暂停监听、关闭图片捕获、开关热键与开机自启（热键改动需重启）。

## 数据存储

- 历史：`%APPDATA%\clipboard-manager\history.json`（旧版纯文本历史会自动迁移）
- 设置：`%APPDATA%\clipboard-manager\settings.json`
- 图片：`%APPDATA%\clipboard-manager\images\`

删除整个 `clipboard-manager` 目录即可重置全部数据。

## 许可

MIT
