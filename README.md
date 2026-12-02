# Clipboard Manager（Rust 版剪贴板管理器）

一个用 Rust 编写的 **Windows 图形界面剪贴板管理器**。后台常驻，自动记录复制过的文本，随时搜索并一键恢复。

## 功能

- **自动记录**：约每 400ms 检查剪贴板，新文本自动入历史（去重、忽略空内容、单条上限 64KB）
- **图形界面**：基于 `egui` 的卡片式列表，点击条目即可复制回剪贴板
- **搜索过滤**：按内容关键字实时搜索，支持只看"已固定"条目
- **固定 / 删除**：📌 固定重要条目（清理时优先保留），✕ 删除单条，🗑 一键清空
- **系统托盘**：点"⬇ 隐藏到托盘"后常驻托盘；双击图标或 `Ctrl+Shift+V` 唤起/隐藏；右键菜单退出
- **开机自启**：设置里一键开关（写注册表 `Run` 项）
- **本地持久化**：历史与设置以 JSON 保存到 `%APPDATA%\clipboard-manager\`

> 当前版本只记录 **UTF-8 文本**（图片等格式暂不保存）。

## 架构与性能设计

这个版本针对"低消耗、低内存、快响应"做了专门的架构重构：

| 优化点 | 做法 | 收益 |
| --- | --- | --- |
| **状态模型** | 主线程独占权威状态，UI 直接借用 | 每帧**零克隆**、无锁竞争 |
| **线程通信** | `mpsc` channel 事件总线替代全局 `Mutex` | 三个线程互不阻塞 |
| **重绘策略** | 事件驱动 `request_repair`，移除定时轮询重绘 | 空闲时 **0 CPU** |
| **搜索过滤** | 可见条目索引缓存，仅在查询/过滤/数据变化时重算 | 避免每帧全表扫描 |
| **磁盘 IO** | 独立保存线程 + 防抖合并，连续变更只写一次 | 频繁复制也不卡 UI |
| **剪贴板** | 复用单个 `Clipboard` 实例 | 避免反复打开系统剪贴板 |
| **内存** | 单条 64KB 上限、历史条数上限、按需分配 | 占用稳定可控 |

数据流：

```
剪贴板线程 ──NewText──┐
托盘/热键线程 ─事件───┼──▶ [主线程 App 独占状态] ──SaveCommand──▶ 保存线程(防抖) ──▶ JSON
                      └── 控制通道 Settings/Ignore ──▶ 剪贴板线程
```

## 技术栈

| 用途 | 库 |
| --- | --- |
| GUI | `eframe` / `egui` 0.31 |
| 剪贴板读写 | `arboard` 3 |
| 系统托盘 / 热键 / 注册表 | `windows-sys` 0.59（原生 Win32 API） |
| 序列化 | `serde` + `serde_json` |
| 时间 / 路径 | `chrono` / `dirs` |

## 构建

在 Windows 上（需 [Rust](https://rustup.rs/) 与 MSVC Build Tools）：

```powershell
cd clipboard-manager
cargo build --release
```

产物在 `target\release\clipboard-manager.exe`。也可直接运行 `build.ps1` 自动复制到项目根目录。

Linux 交叉编译（已验证可用）：

```bash
sudo apt install gcc-mingw-w64-x86-64
rustup target add x86_64-pc-windows-gnu
cargo build --release --target x86_64-pc-windows-gnu
```

## 使用说明

1. 启动后正常复制文本，历史自动出现在列表顶部。
2. 点击条目 → 内容写回剪贴板，可直接 `Ctrl+V` 粘贴。
3. 点 📍 固定、点 📌 取消固定；固定条目超出上限时不会被清理。
4. 窗口右上角"⬇ 隐藏到托盘"只是隐藏窗口；彻底退出请在托盘右键菜单选择"退出"。
5. `Ctrl+Shift+V` 随时唤起/隐藏窗口。
6. 设置中可调整保留上限（默认 200）、暂停监听、开关热键与开机自启（热键改动需重启）。

## 数据存储

- 历史：`%APPDATA%\clipboard-manager\history.json`
- 设置：`%APPDATA%\clipboard-manager\settings.json`

删除这两个文件即可重置全部数据。

## 许可

MIT
