# Changelog

All notable changes to SeamDrag are documented in this file.

## [v0.5.0] - 2026-12-27

### Added
- **Rust 原生重构（`seamdrag-rs/`）**：使用 Rust 与 `windows-sys` 纯 Win32/DWM API 重写全部核心功能、托盘图标、右键菜单、DPI 自适应设置窗口及 `--self-test` 回归套件；完全脱离 .NET 运行时依赖。
- **内置全局光标平滑跨屏（`WH_MOUSE_LL`）**：参考 LittleBigMouse 机制，在独立高优先级 STA 线程上实时拦截跨中缝与盲区的鼠标移动，直接按物理比例定位并吞掉原生跳动事件，使单光标和拖动窗口均保持直线平移。
- **盲区穿透加固与安全跳过**：关闭 Windows「在显示器之间轻松移动光标」后，持续向右推挤 4K 屏上下盲区边缘仍可平滑穿入右屏，返回盲区时自动留出防反弹余量；检测到单屏 `ClipCursor` 锁定（如全屏游戏）时自动跳过。
- **托盘与配置新增 `SmoothCursor` 开关**：支持随时启用或关闭全局光标平滑跨屏，兼容既有 `%LOCALAPPDATA%\CrossScreenDrag\settings.json` 与自启动注册表项。

### Changed
- **体积与性能大幅优化**：单文件 `SeamDrag.exe` 从 **49.31 MB**（.NET 10 自包含）降至 **509 KB**（缩小约 99%），启动耗时降至约 **25 ms**，常驻内存约 **10 MB**。
- **避免双重补偿**：`WH_MOUSE_LL` 钩子启用时，拖动步进不再重复执行事后 `SetCursorPos` 拉回。
- 更新 `publish.cmd` 改为构建 Rust `x86_64-pc-windows-gnu` 发布包。

### Removed
- 移除早期 C# / .NET 原型目录（`CrossScreenDrag/`、`Step1Verify/`）及对应启动脚本。

### Verified
- `dist\portable\SeamDrag.exe --self-test` 全部通过（退出码 `0`），覆盖端到端像素拼接、鼠标跨缝补偿、中缝防爆炸、盲区往返、斜拖、System/Unaware DPI 落位、校准、暂停/排除、Snap 贴靠与兼容、SeamCursorHook 10 项以及托盘与设置窗。

## [v0.4.0] - 2026-12-26

### Added
- **Win11 贴靠与 Snap Layouts 配合**：结合 `IsWindowArranged` 与工作区几何判定，靠近顶边、外侧边或顶中 Snap Layouts 栏时替身自动半透明让位，松手保留系统贴靠结果。
- **自动物理尺寸校准**：通过 GDI `CreateDCW` / `GetDeviceCaps(HORZSIZE/VERTSIZE)` 自动识别主屏物理毫米尺寸。
- **多应用兼容性加固**：跳过 `DWMWA_CLOAKED` 隐藏窗、无激活/穿透悬浮层、系统 XAML Island / CoreWindow 与无边框全屏窗口；拖动中窗口隐藏自动安全中止；补充最小宽度（`WM_GETMINMAXINFO`）中缝钳位。

### Changed
- 发布脚本切换为单文件便携版 `dist\portable\SeamDrag.exe`，支持 `--tray` 显式参数并自动迁移旧 `CrossScreenDrag` 自启动项。
- 移除硬编码 Y 偏移，改为动态读取显示器拓扑。

## [v0.3.0] - 2026-12-25

### Added
- 发布自包含单文件便携版（Windows x64，免装 .NET Desktop Runtime）。
- 新增系统托盘图标、暂停/恢复、重新检测显示器、毫米级高低差与间距校准、排除进程列表、平滑贴边开关与可选登录启动。
- 支持配置与轮转日志写入 `%LOCALAPPDATA%\CrossScreenDrag\`。
- 新增斜拖补偿、松手过渡与 4 ms 拖动期定时器，优化混合 DPI（Per-Monitor / System / Unaware）跨屏落位稳定性。
