# 系统架构文档（v2.0 Rust 原生版）

## 1. 整体架构

```mermaid
flowchart LR
    subgraph PC["Windows 电脑端 (LanToolbox.exe · Rust)"]
        UI_PC["WebView2 (tao + wry) / 浏览器<br/>(/pc 液态玻璃控制台)"]
        HTTP["axum 0.8 + tokio<br/>(:8080, 自动避让, 内嵌 ui/)"]
        TCP["TCP 音频直传服务<br/>(:8081 LAUD 协议)"]
        UDP["UDP 自动发现响应<br/>(:8082)"]
        AUDIO["AudioEngine<br/>(cpal WASAPI Loopback)"]
        CLIP["Win32 剪贴板监听<br/>(AddClipboardFormatListener)"]
        STATS["传输速率与进度统计<br/>(AtomicU64 + ActiveTransfers)"]
        FS["文件存储 (SharedFiles/)<br/>.part 原子写入 + Range 下载"]
        UPD["自更新模块<br/>(reqwest + GitHub Releases)"]
    end

    subgraph Mobile["手机端"]
        WEB["手机浏览器 (/)<br/>零安装工具箱"]
        APK["LanToolbox.apk (LAN 工具箱)<br/>AudioStreamService + ToolboxSyncService"]
    end

    GH["GitHub Releases"]

    UI_PC <-->|REST / WebSocket| HTTP
    WEB <-->|REST / WebSocket| HTTP
    AUDIO --> TCP
    AUDIO --> HTTP
    CLIP <--> HTTP
    STATS --> HTTP
    FS <--> HTTP
    TCP -->|Float32 PCM| APK
    HTTP <-->|/ws 剪贴板与速率| APK
    APK <-->|UDP Broadcast| UDP
    UPD -.->|HTTPS 检查/下载| GH
```

## 2. 模块职责

| 模块 | 位置 | 职责 |
| :--- | :--- | :--- |
| 入口与桌面窗口 | `src/main.rs` | 解析 CLI 参数（`-p`、`-t`、`-d`、`--browser`、`--headless`），探测空闲端口，启动后台 Tokio 运行时与 `tao`+`wry` WebView2 窗口（失败时回退默认浏览器） |
| 核心工具与测试 | `src/core.rs` | 常量定义、共享数据结构、文件名清洗、IP 优先级、RFC 5987 编码、二维码 SVG、PCM Float32→Int16 转换、磁盘剩余空间查询与单元测试 |
| 共享状态与统计 | `src/state.rs` | 管理文件索引、剪贴板历史、二维码缓存、广播通道以及活跃传输任务与字节速率统计 |
| 音频采集引擎 | `src/audio.rs` | 基于 `cpal` 0.18 的 WASAPI Loopback 独立工作线程，支持设备枚举缓存、热切换、多采样格式兼容、实时峰值计算 |
| Win32 剪贴板 | `src/clipboard.rs` | 创建隐藏消息窗口并注册 `AddClipboardFormatListener`，事件驱动响应 `WM_CLIPBOARDUPDATE`（零轮询），同时支持 UTF-16 安全写入与回环去重 |
| 网络与广播服务 | `src/net_services.rs` | UDP `8082` 自动发现响应、TCP `8081` `LAUD` 低延迟音频服务、每 150ms 音频状态与每 500ms 传输速率广播 |
| HTTP / WS 服务 | `src/web.rs` | `axum` 0.8 路由、编译期内嵌 `ui/` 资源、无上限流式上传（1MB 异步缓冲 + `.part` 原子重命名 + 磁盘余量校验）、支持 `Range` 的 1MB 流式下载与实时速率计数 |
| 自更新 | `src/updater.rs` | 调用 GitHub Releases API 对比版本，严格校验来源域名并生成带 `chcp 65001` 的延迟替换批处理脚本 |
| 前端设计系统 | `ui/style.css` | 统一 Liquid Glass 视觉语言，新增速率胶囊、进度条卡片与最新剪贴板高亮横幅 |
| Android 伴侣 App | `android/src/com/lanaudio/` | `AudioStreamService`（低延迟后台音频）、`ToolboxSyncService`（纯 JDK RFC 6455 WebSocket 接收电脑剪贴板与速率）、`ClipboardCopyReceiver`（通知栏一键复制动作） |

## 3. 关键设计决策

1. **为什么从 Python 迁移到 Rust？**
   - 原 PyInstaller `--onefile` 每次启动需解压临时目录，且 `aiohttp` 同步写盘与纯 Python 音频采样转换在高负载下影响延迟；Rust 编译出真·单文件原生 EXE，冷启动毫秒级，异步 I/O 轻松跑满局域网带宽。
2. **为什么保持 `package="com.lanaudio"` 并更名展示为「LAN 工具箱 / `LanToolbox.apk`」？**
   - 保留原包名并递增 `versionCode="2"`，可让已安装旧版 `LanAudio.apk` 的手机直接覆盖升级，保留已保存的 IP、端口、音量与电池优化白名单。
3. **为什么不直接限制上传 2GB？**
   - 局域网工具采用全流式写盘（内存占用恒定），硬编码 2GB 会阻挡 4K 视频、镜像与安装包。改为动态检查磁盘剩余空间并预留 200MB 安全空间，配合 `.part` 临时文件避免半成品污染共享目录。
4. **为什么手机端需要 `LanToolbox.apk` 才能“自动写入剪贴板”？**
   - 手机浏览器出于隐私限制且局域网多为 HTTP 非安全上下文，无法在后台静默写入系统剪贴板。原生 App 通过 `ToolboxSyncService` 保持 `/ws` 长连接，收到推送后同时执行 `setPrimaryClip()` 与带「复制」按钮的系统通知，兼顾流畅度与各家国产 ROM 的后台策略差异。
