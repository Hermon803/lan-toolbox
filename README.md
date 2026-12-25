# LAN Toolbox

高性能轻量级局域网工具箱（**v2.1.2**，Rust 原生桌面端 + Google Material Design 3 界面），集 **电脑间 P2P 配对直传**、**流式文件夹互传**、**文本 + 截图双向剪贴板**、**不限大小文件互传** 与 **电脑音频低延迟转发** 于一体。

## v2.1.2 核心升级

- **Google Material Design 3 全面重设计**：彻底移除旧版暗色霓虹毛玻璃，升级为清爽的 Material You 浅色主题（Google Blue `#0B57D0`），支持浅色 / 深色一键切换并记忆偏好；手机端配备悬浮式 M3 底部导航栏。
- **全新品牌图标**：提供 `assets/` 图标套件，Windows EXE 通过 `build.rs` 内嵌多分辨率 `.ico`，Web 提供 `/favicon.ico` 与 `/favicon.png`，Android App 内置全密度 `mipmap` 启动图标。
- **电脑间 P2P 配对与直传 (`src/peers.rs`)**：
  - UDP `8082` 双向发现局域网内在线电脑（新增 `deviceId`），也支持手动输入 `IP:端口`。
  - 6 位一次性配对码（120 秒有效期）交换随机 Bearer Token，所有对端长连接 `/ws/peer` 与入站直传接口强制鉴权（`401/403`）。
  - 支持按设备独立设置同步模式（`双向` / `仅发` / `仅收` / `暂停`），文件与文件夹免确认直达对方 `SharedFiles/` 并弹出非阻塞 WinRT 通知。
- **零临时文件流式文件夹互传 (`src/folder_stream.rs`)**：
  - 电脑端提供原生「发送文件夹」选择框（`IFileOpenDialog`）与智能 `zstd` 压缩切换（`自动 / 关闭 / 开启`）；浏览器端支持 `webkitdirectory` 零依赖流式 Store-TAR 上传。
  - 下载文件夹采用零临时文件 ZIP32/ZIP64 Store 流式打包（实时 CRC-32 + UTF-8 中文名），手机与电脑自带解压器可直接打开。
  - 解包过程使用 `.part_dir` RAII 自动清理，严格拦截路径穿越、盘符、符号链接、保留名并校验 200MB 磁盘安全余量。
- **文本 + PNG 截图剪贴板与防回环 (`src/clipboard.rs`)**：
  - 电脑端事件驱动监听文本与截图（`"PNG"` / `CF_DIBV5` / `CF_DIB`，上限 20MB），Web 端支持缩略图预览、灯箱放大、复制与下载 PNG。
  - 基于 `originDeviceId` + SHA-256 `contentHash` + 本地去重环 + 写入前 5s TTL 彻底消除多端回环。
- **修复 WASAPI 瞬态 `Xrun` 误报 (`src/audio.rs`)**：忽略瞬态 `ErrorKind::Xrun` / `RealtimeDenied` / underrun / overrun 并限频软日志，下一有效帧自动清除残留错误，杜绝误显示「已暂停」与红色错误横幅。
- **Android 伴侣 App v2.1 (`LanToolbox.apk` /「LAN 工具箱」)**：同步升级为 M3 浅色界面与新图标（`versionCode="3"`、`versionName="2.1"`，保留 `package="com.lanaudio"` 可直接覆盖升级）；新增接收电脑截图 `BigPictureStyle` 通知及「打开/保存截图」（Android 10+ 免权限保存至 `Pictures/LanToolbox`）。

## 保留的 v2.0 核心能力

- **Rust 原生单文件 `LanToolbox.exe`**：基于 `tokio` + `axum` + `cpal` + `windows` + `tao`/`wry`，静态 UI 与图标编译期内嵌，零解压秒开。
- **不限单文件大小与实时速率**：取消 2GB 上限，1MB 流式分块与 `.part` 原子落盘，支持 HTTP `Range` 断点续传，双端实时展示 `↑/↓` 速率、进度条与 ETA。
- **低延迟音频转发**：TCP `8081` `LAUD` Float32 PCM 直传 Android App（`32f·LL → 32f → 16i·LL → 16i` 降级）及 `/ws/audio` 网页收听。

## 快速使用

1. 前往 [Releases](https://github.com/Hermon803/lan-toolbox/releases) 下载 `LanToolbox.exe`（Windows）与可选的 `LanToolbox.apk`（Android）。
2. 双击运行 `LanToolbox.exe`（首次运行若弹出防火墙提示，请允许局域网访问）。
3. **手机互联**：连接同一 Wi-Fi，扫码打开网页端；如需后台音频、自动剪贴板与截图通知请安装 `LanToolbox.apk`。
4. **电脑互联**：在双端控制台「局域网在线电脑」中点击配对并确认 6 位配对码，即可开启文本/截图实时同步及文件/文件夹直传。

更多文档：

- [v2.1 设计文档](docs/v2.1-design.md)
- [系统架构](docs/architecture.md)
- [通信协议与 API](docs/protocols.md)
- [CI/CD、开发环境与自更新说明](docs/release-and-update.md)
- [开发规范 (AGENTS.md)](AGENTS.md)
