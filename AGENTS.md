# AGENTS.md

本文件定义了 `lan-toolbox` 仓库的开发规范、架构约定与交付流程，供开发者与 AI 编程助手共同遵守。

## 1. 项目概览

`lan-toolbox`（v2.1.0+）是一个面向个人局域网场景的高性能轻量级单仓库（Monorepo）工具箱，包含：

- **电脑端原生桌面服务 (`Cargo.toml` + `src/` + `ui/` + `assets/`)**：基于 Rust（`tokio` + `axum` + `cpal` + `png` + `sha2` + `tar` + `zstd` + `windows` + `tao`/`wry`），静态资源与图标编译期内嵌，产出免安装单文件 `LanToolbox.exe`（通过 `build.rs` 调用 `rc.exe` 嵌入 `assets/icon.ico`）。
- **双端 Material 3 Web 界面 (`ui/`)**：彻底移除暗色霓虹毛玻璃，统一 Google Material Design 3 浅/深色主题。电脑端控制台 (`/pc`) 支持二维码、音频电平（修复 WASAPI `Xrun` 误报）、文本+截图剪贴板、文件夹流式传输与 P2P 配对管理；手机端 (`/`) 提供悬浮底栏导航、截图高亮卡片、`webkitdirectory` 流式 Store-TAR 上传与 Store-ZIP 下载。
- **Android 伴侣 App (`android/` → `LanToolbox.apk`，显示名「LAN 工具箱」)**：纯 Android SDK（零 Maven/Gradle 依赖），v2.1（`versionCode="3"`、`versionName="2.1"`），M3 浅色界面 + 全密度启动图标，集成 `AudioStreamService` + `ToolboxSyncService`（文本 + PNG 截图通知与 `Pictures/LanToolbox` 保存）。
- **Docker 构建环境 (`docker/Dockerfile`)**：提供可复用的 `android-builder:34` 镜像（JDK 17 + Android SDK 34）。

## 2. 目录规范

```text
lan-toolbox/
├── Cargo.toml               # Rust 依赖与版本号唯一事实源 (APP_VERSION = 2.1.2)
├── build.rs                 # Windows 零依赖构建脚本（调用 rc.exe 嵌入 assets/icon.ico）
├── assets/                  # 统一品牌图标资源
│   ├── icon.png             # 512x512 满版图标（Android mipmap 源）
│   ├── icon_rounded.png     # 512x512 圆角图标（/favicon.png、Android 顶栏）
│   └── icon.ico             # 多分辨率图标（/favicon.ico、EXE 嵌入）
├── src/
│   ├── main.rs              # CLI 参数（含 --discover-port/--data-dir）、Tokio 后端、P2P 连接器、WebView2 窗口
│   ├── core.rs              # 常量、数据结构、文件名清洗、SHA-256、常量时间比对、CSPRNG 令牌/配对码、单元测试
│   ├── state.rs             # 全局状态、递归文件索引、有界 PNG 缓存(8)、5s 去重环、事件广播与速率统计
│   ├── audio.rs             # WASAPI Loopback 采集引擎（忽略瞬态 Xrun/underrun/overrun，帧恢复清除错误）
│   ├── clipboard.rs         # Win32 事件驱动剪贴板（CF_UNICODETEXT + PNG/CF_DIBV5/CF_DIB，20MB 上限，HashRing）
│   ├── dialog.rs            # Windows 原生 IFileOpenDialog 选文件夹与非阻塞 WinRT Toast 通知
│   ├── folder_stream.rs     # 零临时文件流式 TAR + 智能 zstd 压缩/安全解包 + ZIP32/ZIP64 Store 流式导出
│   ├── peers.rs             # P2P 设备持久化 (peers.json)、6 位配对状态机、同步模式、RFC 6455 /ws/peer 客户端
│   ├── net_services.rs      # UDP 8082 双向发现与信标（含 deviceId）、TCP 8081 LAUD 音频服务、定时广播
│   ├── web.rs               # Axum 0.8 HTTP/WS 路由、内嵌 ui/ 与 assets/、文件夹与 P2P 鉴权直传端点
│   └── updater.rs           # GitHub Releases 自更新检查、下载与延迟替换脚本
├── ui/                      # 双端共享的 Google Material Design 3 Web UI（编译期内嵌进 EXE）
│   ├── style.css            # M3 浅/深色令牌与组件样式
│   ├── pc.html              # 电脑端控制台 (/pc)
│   └── index.html           # 手机端工具箱 (/)
├── android/                 # Android 伴侣 App (LanToolbox.apk / LAN 工具箱, v2.1)
│   ├── AndroidManifest.xml  # 保持 package="com.lanaudio", versionCode="3", versionName="2.1"
│   ├── build.sh             # 容器内构建与签名脚本（默认产出 LanToolbox.apk）
│   ├── res/                 # M3 浅色样式/布局与 mipmap-{mdpi..xxxhdpi}/ic_launcher.png
│   └── src/com/lanaudio/
│       ├── MainActivity.java
│       ├── AudioStreamService.java
│       ├── ToolboxSyncService.java
│       └── ClipboardCopyReceiver.java
├── docker/
│   └── Dockerfile           # 可复用 Android 构建镜像定义
├── docs/                    # v2.1 设计文档、架构、协议与发版文档
├── .github/workflows/       # CI / Release 自动化工作流
└── build.bat                # Windows 单文件 EXE 本地 Rust 构建脚本（纯 ASCII）
```

**约定**：
- 运行时用户数据与敏感状态（`SharedFiles/`、`peers.json`）、临时文件（`*.part`、`*.part_dir`、`*.exe.new`、`_lan_toolbox_update.bat`）、Rust 构建产物（`target/`、`dist/`、`Cargo.lock`）、Android 签名密钥与 APK（`*.keystore`、`android/*.apk`）**禁止提交到 Git**（`peers.json` 含已配对设备的 Bearer Token，绝不可入库）。
- 修改核心协议或端口时，必须同步更新 `docs/protocols.md` 与 `android/` 客户端代码。

## 3. 端口与协议约定

| 端口 | 协议 | 用途 |
| :--- | :--- | :--- |
| `8080` | HTTP / WebSocket | 电脑端控制台 `/pc`、手机端 `/`、图标 `/favicon.{ico,png}`、REST API、`/ws`、`/ws/audio`、`/ws/peer`（Bearer 鉴权） |
| `8081` | TCP (`LAUD`) | Android App 低延迟音频直传（Float32 PCM，`TCP_NODELAY`，2s 静音心跳 `0x00000000`） |
| `8082` | UDP | 局域网双向发现与信标（请求 `LAUD_DISCOVER`，响应/信标 JSON 含 `magic`/`deviceId`/`name`/`tcpPort`/`httpPort`/`version`） |

## 4. 编码与安全底线

- **保持轻量与零冗余**：静态 UI 与图标通过 `include_str!` / `include_bytes!` 编译期内嵌，`build.rs` 直接调用 `rc.exe`，避免引入 Electron / Gradle / 重型运行时。
- **Windows 兼容**：
  - 用户共享文件统一读写 `<data_dir>/SharedFiles/`，对端配对状态写入 `<data_dir>/peers.json`（`<data_dir>` 默认 `EXE_DIR`，可由 `--data-dir` 覆盖）。
  - `.bat` 脚本保持纯 ASCII + CRLF，避免中文编码解析错位。
- **文件与文件夹传输安全**：
  - 不设硬编码 2GB 限制，上传/解包持续校验磁盘剩余空间（预留 200MB 安全余量）。
  - 单文件写入 `.part`、文件夹解包写入 `.part_dir`（RAII `Drop` 自动清理），完成后原子重命名。
  - 文件名经 `sanitize_filename()` 过滤；TAR 解包拒绝绝对路径、盘符、反斜杠、`..`、Windows 保留名、非法字符、符号链接/硬链接/设备文件/FIFO 及 >128 层嵌套。
  - 下载支持 HTTP `Range` 断点续传与零临时文件 Store-ZIP 文件夹导出。
- **P2P 配对与鉴权**：
  - 6 位配对码采用拒绝采样生成（120s TTL、单次消费、连续错误 5 次即作废、常量时间比对）；接收端视图与通知绝不暴露/回显 `code`，`accept: true` 必须提交 6 位数字 `code` 校验；`token` 为 64 位十六进制 CSPRNG 随机串且绝不出现在 `GET /api/peers` 响应中。
  - `/ws/peer` 与 `/api/peers/incoming/*` 必须强制校验 Bearer Token（无效/缺失返回 `401`，`syncMode` 不允许返回 `403`）。
  - 读取本地路径或审批配对的特权端点（`/api/local/pick-folder`、`/api/peers/pair/respond`、`/api/peers/send-folder`、`/api/peers/send-file`）必须通过 `require_loopback` 校验（非回环返回 `403`）。
- **前端 XSS 与视觉约定**：
  - 双端 HTML 坚持 Google Material Design 3 浅/深色样式（禁止回退暗色霓虹毛玻璃）；动态内容统一 `esc()` 转义与事件委托，禁止在内联 `onclick` 中拼接 `JSON.stringify`。
- **实时音频原则**：有界队列（满时丢弃防堆积）；忽略瞬态 `ErrorKind::Xrun`/underrun/overrun，仅致命错误暂停报错；Android `AudioTrack` 保留 `32f·LL -> 32f -> 16i·LL -> 16i` 多级兼容降级。
- **剪贴板安全与防回环**：
  - 事件驱动监听文本（`CF_UNICODETEXT` 优先）与截图（PNG/DIB，上限 20MB，内存最多缓存 8 张）；写入前标记 5s TTL 哈希并配合 `HashRing(32)` + `originDeviceId` 防回环。
  - Android 端同时支持文本剪贴板兜底通知与截图 `BigPictureStyle` 通知/相册保存（校验 `imageId` 防路径/SSRF 风险）。
- **非阻塞通知与自更新安全**：WinRT Toast 通过环境变量传参杜绝命令注入，且单文件接收通知仅指向 `SharedFiles/` 目录而非具体文件（防止点击直接启动 `.exe`/`.bat`）；自更新仅接受 `https://github.com/` 与 `https://objects.githubusercontent.com/`。

## 5. 本地开发与验证命令

```powershell
# 运行源码（浏览器模式）
cargo run -- --browser

# 运行源码（无头模式 / 指定隔离端口与数据目录便于 P2P 双实例测试）
cargo run -- --headless -p 18080 -t 18081 --discover-port 18082 --data-dir .\tmp-node-a

# 检查与单元测试
cargo check --all-targets
cargo test --verbose

# 打包 Windows 单文件 Release EXE（含 assets/icon.ico 嵌入）
.\build.bat

# 使用 Docker 编译 Android APK (LanToolbox.apk)
docker run --rm -v "${PWD}/android:/workspace" android-builder:34 bash /workspace/build.sh /workspace /workspace/LanToolbox.apk
```

## 6. 分支、提交与发版规范

- 提交信息推荐使用 Conventional Commits：`feat:`、`fix:`、`docs:`、`refactor:`、`chore:`、`ci:`。
- 版本号以 `Cargo.toml` 中的 `package.version` 为唯一事实源（SemVer：`MAJOR.MINOR.PATCH`，当前 `2.1.2`）。
- 发版流程：
  1. 更新 `Cargo.toml` 版本号（及必要的 `android/AndroidManifest.xml` `versionCode`/`versionName`）并提交到 `main`。
  2. 打标签并推送：`git tag v2.1.2 && git push origin v2.1.2`。
  3. GitHub Actions 自动构建 `LanToolbox.exe` 与 `LanToolbox.apk` 并发布到 GitHub Releases。
