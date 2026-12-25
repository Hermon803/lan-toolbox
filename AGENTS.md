# AGENTS.md

本文件定义了 `lan-toolbox` 仓库的开发规范、架构约定与交付流程，供开发者与 AI 编程助手共同遵守。

## 1. 项目概览

`lan-toolbox` 是一个面向个人局域网场景的轻量级单仓库（Monorepo）工具箱，包含：

- **电脑端桌面服务 (`app.py` + `ui/`)**：基于 Python + `aiohttp` + `pywebview`，PyInstaller 打包为免安装单文件 `LanToolbox.exe`（约 12–14 MB）。
- **手机端网页工具箱 (`ui/index.html`)**：零安装，扫码即可使用双向剪贴板、文件互传、网页版音频收听。
- **Android 原生音频客户端 (`android/`)**：纯 Android SDK（零 Maven/Gradle 依赖），使用 `ForegroundService` + `AudioTrack` 低延迟直出，支持后台/锁屏不断连。
- **Docker 构建环境 (`docker/Dockerfile`)**：提供可复用的 `android-builder:34` 镜像（JDK 17 + Android SDK 34）。

## 2. 目录规范

```text
lan-toolbox/
├── app.py                   # 电脑端后端入口（HTTP/WS + TCP 8081 + UDP 8082 + 自更新）
├── ui/                      # 双端共享的 Liquid Glass Web UI
│   ├── style.css            # 统一液态玻璃设计系统
│   ├── pc.html              # 电脑端控制台 (/pc)
│   └── index.html           # 手机端工具箱 (/)
├── android/                 # Android 原生低延迟音频接收 App
│   ├── AndroidManifest.xml
│   ├── build.sh             # 容器内构建与签名脚本
│   ├── res/
│   └── src/com/lanaudio/
├── docker/
│   └── Dockerfile           # 可复用 Android 构建镜像定义
├── docs/                    # 系统架构、协议规范与发版文档
├── tests/                   # 自动化单元测试（不得依赖物理声卡/图形界面）
├── .github/workflows/       # CI / Release 自动化工作流
├── requirements.txt         # Python 运行依赖
└── build.bat                # Windows 单文件 EXE 本地打包脚本
```

**约定**：
- 运行时用户数据（`SharedFiles/`）、临时构建产物（`build/`、`dist/`、`*.spec`）、签名密钥（`*.keystore`）与 `.venv/` **禁止提交到 Git**。
- 修改核心协议或端口时，必须同步更新 `docs/protocols.md` 与 `android/` 客户端代码。

## 3. 端口与协议约定

| 端口 | 协议 | 用途 |
| :--- | :--- | :--- |
| `8080` | HTTP / WebSocket | 电脑端控制台 `/pc`、手机端 `/`、REST API、`/ws` 实时同步、`/ws/audio` 网页音频（若被占用自动顺延查找空闲端口） |
| `8081` | TCP (`LAUD`) | Android App 低延迟音频直传（48kHz / 32-bit Float PCM，`TCP_NODELAY`，2s 静音心跳 `0x00000000`） |
| `8082` | UDP | 局域网自动发现（请求 `LAUD_DISCOVER`，响应 JSON 含 `magic`/`name`/`tcpPort`/`httpPort`） |

## 4. 编码与 UI 规范

- **保持轻量**：避免引入重型框架（Electron / Qt / Gradle / NumPy / Pillow）。
- **Windows 兼容**：
  - 静态资源通过 `BUNDLE_DIR`（兼容 `sys._MEIPASS`）读取，用户文件统一写入 `APP_DIR / "SharedFiles"`。
  - `.bat` 脚本保持纯 ASCII + CRLF，避免中文编码解析错位。
- **实时音频原则**：宁可丢弃最旧帧（有界队列），绝不允许堆积延迟；`AudioTrack` 初始化必须保留 `32f·LL -> 32f -> 16i·LL -> 16i` 多级兼容降级。
- **安全底线**：
  - 文件上传必须经 `sanitize_filename()` 过滤危险字符并防止路径穿越。
  - 自更新仅接受 `https://github.com/` 与 `https://objects.githubusercontent.com/` 来源的下载地址。
- **UI 风格**：延续 `ui/style.css` 的 Liquid Glass（液态玻璃）语言：动态极光背景、半透明磨砂玻璃卡片、高光内描边与胶囊控件。

## 5. 本地开发与验证命令

```powershell
# 运行源码（浏览器模式）
.venv\Scripts\python.exe app.py --browser

# 运行源码（无头模式，适合接口调试）
.venv\Scripts\python.exe app.py --headless

# 语法检查与单元测试
.venv\Scripts\python.exe -m py_compile app.py
.venv\Scripts\python.exe -m unittest discover -s tests -v

# 打包 Windows 单文件 EXE
.\build.bat

# 使用 Docker 编译 Android APK
docker build -t android-builder:34 ./docker
docker run --rm -v "${PWD}/android:/workspace" android-builder:34 bash /workspace/build.sh /workspace /workspace/LanAudio.apk
```

## 6. 分支、提交与发版规范

- 提交信息推荐使用 Conventional Commits：`feat:`、`fix:`、`docs:`、`refactor:`、`chore:`、`ci:`。
- 版本号以 `app.py` 中的 `APP_VERSION` 为唯一事实源（SemVer：`MAJOR.MINOR.PATCH`）。
- 发版流程：
  1. 更新 `APP_VERSION`（及必要的 `android/AndroidManifest.xml` 版本号）并提交到 `main`。
  2. 打标签并推送：`git tag v1.0.1 && git push origin v1.0.1`。
  3. GitHub Actions 会自动构建 `LanToolbox.exe` 与 `LanAudio.apk` 并发布到 GitHub Releases。
  4. 已分发的用户点击电脑端右上角 **「检查更新」** 即可完成原地自更新。
