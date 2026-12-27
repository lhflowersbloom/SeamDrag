# SeamDrag

让 Windows 11 窗口与鼠标光标在跨屏时保持物理尺寸和高度对齐，消除中缝处的缩放、跳动与盲区卡墙。

适合左右相邻、物理尺寸相同、分辨率与缩放比例不同的双屏组合（例如 27 英寸 4K 150% + 2K 100%）。

**[下载 SeamDrag.exe（Windows 11 x64）](https://github.com/lhflowersbloom/SeamDrag/releases/latest/download/SeamDrag.exe)** · **约 509 KB 单文件原生程序**（Rust + 纯 Win32/DWM），双击即用，无需安装 .NET 或任何运行时。

## 核心特性

- **无缩放跨缝拼接**：通过常驻双屏 DWM 实时缩略图画布，拖动窗口跨越中缝时两侧保持一致的物理大小与高度。
- **全局光标平滑跨屏（`WH_MOUSE_LL`）**：在独立高优先级线程实时拦截跨缝与盲区移动，单光标与拖动窗口均按物理高度直线平移，同时消除 4K 上下 1/4 盲区卡墙；单屏锁定光标（如全屏游戏）时自动跳过。
- **Win11 贴靠与 Snap Layouts 配合**：接近顶边、外侧边或顶中 Snap Layouts 栏时替身自动半透明让位，松手保留系统贴靠结果。
- **多 DPI 应用兼容**：正确处理 Per-Monitor、System Aware、Unaware 窗口的跨屏落位与尺寸保护；跳过隐藏/穿透悬浮层与无边框全屏窗；拖动中窗口隐藏或按 `Esc` 时安全还原。
- **极简原生体积**：从 49.3 MB（.NET 自包含）重构为 **509 KB** 纯 Win32 原生二进制，冷启动约 **25 ms**，常驻内存约 **10 MB**。

## 使用说明

1. 双击运行 `SeamDrag.exe`，程序会在任务栏托盘区（可能位于 `^` 隐藏图标中）常驻。
2. **托盘右键菜单**：
   - 暂停 / 恢复跨屏拖动
   - 全局光标平滑跨屏开关（默认开启）
   - 屏幕校准和应用排除（自动读取主屏物理毫米尺寸，支持高低差 / 边框间距微调与进程排除）
   - 重新检测显示器
   - 登录时启动（普通权限）
   - 打开配置和日志目录（`%LOCALAPPDATA%\CrossScreenDrag\`）
3. **管理员权限窗口**：接管以管理员身份运行的窗口时，请右键以管理员身份运行 `SeamDrag.exe`。
4. **系统设置建议**：可放心关闭 Windows「设置 → 系统 → 显示 → 多显示器」中的「在显示器之间轻松移动光标」，SeamDrag 内置钩子会自动处理盲区穿透。
5. **快捷键**：`Esc` 取消当前拖动；`Ctrl + Alt + Shift + Q` 紧急恢复所有窗口并退出。

## 构建与自检

需要 Rust（`stable-x86_64-pc-windows-gnu`）与 MinGW 工具链：

```cmd
publish.cmd
```

输出位于 `dist\portable\SeamDrag.exe`。也可直接执行：

```cmd
cargo build --manifest-path seamdrag-rs\Cargo.toml --release --target x86_64-pc-windows-gnu
dist\portable\SeamDrag.exe --self-test
```

## 目录说明

- `seamdrag-rs/`：当前主工程（Rust + `windows-sys` 纯 Win32/DWM 实现）
- `CrossScreenDrag/`：早期 C# / .NET 10 原型参考
- `Step1Verify/`：早期 DWM 可行性验证工具
- [CHANGELOG.md](CHANGELOG.md)：版本更新记录
