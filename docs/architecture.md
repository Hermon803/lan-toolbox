# 系统架构文档

## 1. 整体架构

```mermaid
flowchart LR
    subgraph PC["Windows 电脑端 (LanToolbox.exe)"]
        UI_PC["WebView2 / 浏览器<br/>(/pc 液态玻璃控制台)"]
        HTTP["aiohttp HTTP + WS<br/>(:8080, 自动避让)"]
        TCP["TCP 音频直传服务<br/>(:8081 LAUD 协议)"]
        UDP["UDP 自动发现响应<br/>(:8082)"]
        AUDIO["AudioEngine<br/>(WASAPI Loopback)"]
        CLIP["剪贴板监听线程<br/>(pyperclip)"]
        FS["文件存储<br/>(SharedFiles/)"]
        UPD["自更新模块<br/>(GitHub Releases API)"]
    end

    subgraph Mobile["手机端"]
        WEB["手机浏览器 (/)<br/>零安装工具箱"]
        APK["LanAudio.apk<br/>(ForegroundService + AudioTrack)"]
    end

    GH["GitHub Releases"]

    UI_PC <-->|REST / WebSocket| HTTP
    WEB <-->|REST / WebSocket| HTTP
    AUDIO --> TCP
    AUDIO --> HTTP
    CLIP <--> HTTP
    FS <--> HTTP
    TCP -->|48kHz 32f PCM| APK
    APK <-->|UDP Broadcast| UDP
    UPD -.->|HTTPS 检查/下载| GH
```

## 2. 模块职责

| 模块 | 位置 | 职责 |
| :--- | :--- | :--- |
| 主程序与服务 | `app.py` | 端口检测、启动 `aiohttp` / TCP / UDP 服务、拉起 WebView2 窗口（缺失时回退默认浏览器） |
| 音频采集引擎 | `app.py` (`AudioEngine`) | 枚举 WASAPI Loopback 设备、支持热切换、实时计算峰值电平、向 App/网页端分发 PCM |
| 剪贴板同步 | `app.py` (`_clipboard_watcher`) | 轮询系统剪贴板变化并去重，通过 WebSocket 实时广播给所有在线客户端 |
| 文件互传 | `app.py` (`handle_file_*`) | 流式 Multipart 上传（最大 2GB）、安全文件名清洗、RFC 5987 中文下载头、自动避重名 |
| 局域网自动发现 | `app.py` (`_discovery_responder`) | 响应 `LAUD_DISCOVER` UDP 广播，返回主机名与真实服务端口 |
| 自更新 | `app.py` (`_check_github_release` / `_download_and_schedule_replace`) | 对比 GitHub Releases 最新版本，通过延迟批处理脚本原地替换 EXE 并重启 |
| 前端设计系统 | `ui/style.css` | 统一 Liquid Glass 视觉规范（极光背景、磨砂卡片、高光描边、动效） |
| Android 客户端 | `android/src/com/lanaudio/` | 原生 TCP 接收、`AudioTrack` 多级兼容降级播放、唤醒锁/低延迟 Wi-Fi 锁保活 |

## 3. 关键设计决策

1. **为什么使用 `pywebview` 而不是 Electron？**
   - 复用 Windows 自带 Edge WebView2 内核，单文件 EXE 体积仅 ~13 MB，内存占用极低，同时保留完整 CSS `backdrop-filter` 液态玻璃渲染能力。
2. **为什么 Android 使用纯 SDK 而不是 Gradle？**
   - 零外部 Maven 依赖，Docker 构建与 CI 编译仅需几秒钟，产出 APK 约 29 KB。
3. **为什么需要独立 TCP `8081` 端口与 `0` 长度心跳？**
   - 浏览器受后台冻结策略影响容易断连，原生 `ForegroundService` + `TCP_NODELAY` 可实现稳定低延迟播放；Windows WASAPI Loopback 静音时无音频回调，2 秒心跳包用于保活与清理死连接。
4. **为什么增加 `find_free_port()`？**
   - 防止旧实例或其他软件占用 `8080` 时后台绑定失败、前端窗口误连到其他服务而出现黑屏 `404 Not Found`。
