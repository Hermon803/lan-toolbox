# AGENTS.md

本文件定义了 `lan-toolbox` 仓库的开发规范、架构约定与交付流程，供开发者与 AI 编程助手共同遵守。

## 1. 项目概览

`lan-toolbox`（v2.0+）是一个面向个人局域网场景的高性能轻量级单仓库（Monorepo）工具箱，包含：

- **电脑端原生桌面服务 (`Cargo.toml` + `src/` + `ui/`)**：基于 Rust（`tokio` + `axum` + `cpal` + `windows` + `tao`/`wry`），静态资源编译期通过 `include_str!` 内嵌，产出真正的免安装单文件 `LanToolbox.exe`（无解压启动等待）。
- **手机端网页工具箱 (`ui/index.html`)**：零安装，扫码即可使用剪贴板同步（顶部高亮卡片一键复制）、不限大小文件互传（进度条/速率/ETA）、网页版音频收听。
- **Android 伴侣 App (`android/` → `LanToolbox.apk`，显示名「LAN 工具箱」)**：纯 Android SDK（零 Maven/Gradle 依赖），集成 `AudioStreamService`（低延迟后台音频直传）+ `ToolboxSyncService`（纯 JDK RFC 6455 WebSocket 实时剪贴板自动同步、通知栏一键复制、实时上下传速率显示）。
- **Docker 构建环境 (`docker/Dockerfile`)**：提供可复用的 `android-builder:34` 镜像（JDK 17 + Android SDK 34）。

## 2. 目录规范

```text
lan-toolbox/
├── Cargo.toml               # Rust 依赖与版本号唯一事实源 (APP_VERSION)
├── src/
│   ├── main.rs              # CLI 参数、端口探测、Tokio 后台服务线程、tao/wry WebView2 窗口
│   ├── core.rs              # 常量、数据结构、IP 优先级、文件名清洗、二维码 SVG、PCM 转换及单元测试
│   ├── state.rs             # 全局共享状态、事件广播、磁盘与速率统计
│   ├── audio.rs             # WASAPI Loopback 采集引擎（cpal，设备热切换、峰值电平）
│   ├── clipboard.rs         # Win32 事件驱动剪贴板监听（AddClipboardFormatListener）与写入
│   ├── net_services.rs      # UDP 8082 自动发现、TCP 8081 LAUD 音频服务、状态/速率定时广播
│   ├── web.rs               # Axum 0.8 HTTP/WS 路由、内嵌 ui/、流式不限大小上传（.part 原子写入）与 Range 下载
│   └── updater.rs           # GitHub Releases 自更新检查、下载与延迟替换脚本
├── ui/                      # 双端共享的 Liquid Glass Web UI（编译期内嵌进 EXE）
│   ├── style.css
│   ├── pc.html              # 电脑端控制台 (/pc)
│   └── index.html           # 手机端工具箱 (/)
├── android/                 # Android 伴侣 App (LanToolbox.apk / LAN 工具箱)
│   ├── AndroidManifest.xml  # 保持 package="com.lanaudio" 以兼容旧版 LanAudio 原地升级
│   ├── build.sh             # 容器内构建与签名脚本（默认产出 LanToolbox.apk）
│   ├── res/
│   └── src/com/lanaudio/
│       ├── MainActivity.java
│       ├── AudioStreamService.java
│       ├── ToolboxSyncService.java
│       └── ClipboardCopyReceiver.java
├── docker/
│   └── Dockerfile           # 可复用 Android 构建镜像定义
├── docs/                    # 系统架构、协议规范与发版文档
├── .github/workflows/       # CI / Release 自动化工作流
└── build.bat                # Windows 单文件 EXE 本地 Rust 构建脚本（纯 ASCII）
```

**约定**：
- 运行时用户数据（`SharedFiles/`）、临时文件（`*.part`、`*.exe.new`、`_lan_toolbox_update.bat`）、Rust 构建产物（`target/`、`dist/`、`Cargo.lock`）、Android 签名密钥与 APK（`*.keystore`、`android/*.apk`）**禁止提交到 Git**。
- 修改核心协议或端口时，必须同步更新 `docs/protocols.md` 与 `android/` 客户端代码。

## 3. 端口与协议约定

| 端口 | 协议 | 用途 |
| :--- | :--- | :--- |
| `8080` | HTTP / WebSocket | 电脑端控制台 `/pc`、手机端 `/`、REST API、`/ws` 实时事件（含 `transfer_stats`）、`/ws/audio` 网页音频（占用自动顺延） |
| `8081` | TCP (`LAUD`) | Android App 低延迟音频直传（Float32 PCM，`TCP_NODELAY`，2s 静音心跳 `0x00000000`） |
| `8082` | UDP | 局域网自动发现（请求 `LAUD_DISCOVER`，响应 JSON 含 `magic`/`name`/`tcpPort`/`httpPort`/`version`） |

## 4. 编码与安全底线

- **保持轻量与零冗余**：静态 UI 资源通过 `include_str!` 编译期内嵌，避免引入 Electron / Gradle / 重型运行时。
- **Windows 兼容**：
  - 用户共享文件统一读写 `EXE_DIR/SharedFiles/`。
  - `.bat` 脚本保持纯 ASCII + CRLF，避免中文编码解析错位。
- **文件传输安全与大文件支持**：
  - 取消硬编码 2GB 限制，上传前与每写入 32MB 时校验磁盘剩余空间（预留 200MB 安全余量）。
  - 上传写入独立 `.part` 临时文件，完成后原子重命名，中断/出错自动清理。
  - 文件名必须经 `sanitize_filename()` 过滤危险字符并防止路径穿越。
  - 下载支持 HTTP `Range` 断点续传与 1MB 流式分块计数。
- **实时音频原则**：有界队列（满时丢弃防止堆积延迟）；Android `AudioTrack` 必须保留 `32f·LL -> 32f -> 16i·LL -> 16i` 多级兼容降级。
- **剪贴板安全与即时性**：
  - 电脑端使用 Win32 `AddClipboardFormatListener` 事件驱动，杜绝高频轮询。
  - Android 端同时执行 `ClipboardManager.setPrimaryClip()` 与带「复制」按钮的系统通知，兼容国产 ROM 后台剪贴板策略。
- **自更新安全**：仅接受 `https://github.com/` 与 `https://objects.githubusercontent.com/` 来源的下载地址。

## 5. 本地开发与验证命令

```powershell
# 运行源码（浏览器模式）
cargo run -- --browser

# 运行源码（无头模式）
cargo run -- --headless

# 检查与单元测试
cargo check --all-targets
cargo test --verbose

# 打包 Windows 单文件 Release EXE
.\build.bat

# 使用 Docker 编译 Android APK (LanToolbox.apk)
docker run --rm -v "${PWD}/android:/workspace" android-builder:34 bash /workspace/build.sh /workspace /workspace/LanToolbox.apk
```

## 6. 分支、提交与发版规范

- 提交信息推荐使用 Conventional Commits：`feat:`、`fix:`、`docs:`、`refactor:`、`chore:`、`ci:`。
- 版本号以 `Cargo.toml` 中的 `package.version` 为唯一事实源（SemVer：`MAJOR.MINOR.PATCH`）。
- 发版流程：
  1. 更新 `Cargo.toml` 版本号（及必要的 `android/AndroidManifest.xml` `versionCode`/`versionName`）并提交到 `main`。
  2. 打标签并推送：`git tag v2.0.0 && git push origin v2.0.0`。
  3. GitHub Actions 自动构建 `LanToolbox.exe` 与 `LanToolbox.apk` 并发布到 GitHub Releases。
