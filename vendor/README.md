# vendor/egui-winit

这是 [egui-winit](https://crates.io/crates/egui-winit) 0.31.1 的**本地打补丁副本**，
通过 `Cargo.toml` 里的 `[patch.crates-io]` 覆盖上游版本。

## 为什么需要它

`eframe` 0.31.1 对 `egui-winit` 的依赖声明是：

```toml
[dependencies.egui-winit]
version = "0.30.7"
features = ["clipboard", "links"]
default-features = false
```

而 `egui-winit` 的 `links` 特性会拉入 `webbrowser`：

```toml
[features]
links = ["webbrowser"]
```

`webbrowser` 进一步引入 `url` → `idna` → `icu_normalizer` + `icu_collections`
（外加 punycode / percent-encoding / unicode-segmentation）。

整条链**只服务于"用户点击链接时打开浏览器"这一个动作**，对本程序毫无价值，
却让二进制多出约 1 MB 的 ICU 国际化数据与相关初始化开销。

由于 `eframe` 硬编码了 `links` 特性，且 Cargo 的特性是**叠加**语义
（无法从上层"减掉"一个特性），所以只能在 `egui-winit` 这一层处理。

## 改了什么

1. **`Cargo.toml`**
   - 删除 `[dependencies.webbrowser]` 依赖
   - `links = ["webbrowser"]` → `links = []`（保留特性名以满足 eframe 的 feature 约束）
   - 新增 `[target.'cfg(windows)'.dependencies.windows-sys]`（`Win32_UI_Shell` /
     `Win32_UI_WindowsAndMessaging`）

2. **`src/lib.rs`** —— `open_url_in_browser()`
   - 原本：`webbrowser::open(url)`
   - 现在：直接调用 Win32 `ShellExecuteW(hwnd, "open", url, ...)`

   `ShellExecuteW` 由系统完成 URL 分发与默认浏览器选择，行为等价，
   但不再需要任何 URL 解析与国际化数据。

## 效果

- 二进制中 `icu_normalizer` / `icu_collections` / `url-2.` / `idna-` / `webbrowser`
  标记全部消失
- 导入表移除 13 个 OLE 自动化与 URL 相关函数
  （`SHGetKnownFolderPath` / `AssocQueryStringW` / `SetErrorInfo` / `GetErrorInfo` /
  `VariantClear` / `SafeArrayCreateVector` / `SafeArrayPutElement` /
  `SysAllocStringLen` / `SysFreeString` / `SysStringLen` / `lstrlenW` / `wcslen` 等）
- 新增 `ShellExecuteW` 导入

## 升级 egui-winit 时

重新 vendor 上游版本后，需要重新应用上述两处改动。
上游若已移除 `webbrowser` 依赖，则本 patch 可以直接删除。
