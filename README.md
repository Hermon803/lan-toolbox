# LAN Toolbox

高性能轻量级局域网工具箱（**v2.0 Rust 原生重构版**），集 **毫秒级双向剪贴板**、**不限大小文件互传（带实时速率与进度）**、**电脑音频低延迟转发** 于一体。

## v2.0 核心升级

- **Rust 原生单文件引擎 (`LanToolbox.exe`)**：基于 `tokio` + `axum` + `cpal` + `windows` + `tao`/`wry`，静态 UI 编译期内嵌，零解压秒开、极低内存占用。
- **不限文件大小 + 安全落盘**：取消原 2GB 上限，改为动态校验磁盘剩余空间（预留 200MB 余量）；1MB 异步缓冲写入 `.part` 临时文件并在完成后原子重命名，支持中断自动清理与 HTTP `Range` 断点续传下载。
- **全局实时上下传速率 & 进度条**：双端顶栏实时显示服务端统计的 `↑/↓` 速率；上传改用逐文件 `XMLHttpRequest`，展示进度条、已完成/总大小、平滑速率、剩余时间（ETA）与取消按钮。
- **毫秒级事件驱动剪贴板**：电脑端从轮询升级为 Win32 `AddClipboardFormatListener`（`WM_CLIPBOARDUPDATE`），`Ctrl+C` 即刻推送；手机网页端新增顶部高亮复制卡片。
- **Android 伴侣 App 大升级 (`LanAudio.apk` → `LanToolbox.apk` /「LAN 工具箱」)**：
  - 保留原有低延迟 `AudioTrack` 音频直传能力（`32f·LL → 32f → 16i·LL → 16i`）。
  - 新增 `ToolboxSyncService`（纯 JDK WebSocket 客户端）：后台实时接收电脑复制内容，自动尝试写入手机系统剪贴板，并同步弹出带「复制」按钮的通知作为国产 ROM 兜底。
  - 新增「发到电脑」一键推送手机剪贴板、实时上下传速率展示、以及「打开文件互传页」快捷入口。
  - 保留包名 `com.lanaudio`（`versionCode=2`），旧版 `LanAudio.apk` 用户可直接覆盖升级不丢配置。

## 快速使用

1. 前往 [Releases](https://github.com/Hermon803/lan-toolbox/releases) 下载 `LanToolbox.exe`（Windows）与可选的 `LanToolbox.apk`（Android）。
2. 双击运行 `LanToolbox.exe`（首次运行若弹出防火墙提示，请允许局域网访问）。
3. 手机与电脑连接同一 Wi-Fi，扫码即可零安装使用网页端；需要后台音频与剪贴板自动同步请安装 `LanToolbox.apk`。

更多文档：

- [系统架构](docs/architecture.md)
- [通信协议与 API](docs/protocols.md)
- [CI/CD、开发环境与自更新说明](docs/release-and-update.md)
- [开发规范 (AGENTS.md)](AGENTS.md)
