# 系统架构文档（v2.2.0 Rust 原生版）

## 1. 整体架构

```mermaid
flowchart LR
    subgraph PC["Windows 电脑端 (LanToolbox.exe · Rust · M3 图标内嵌)"]
        UI_PC["WebView2 (tao + wry) / 浏览器<br/>(/pc Material 3 控制台)"]
        HTTP["axum 0.8 + tokio<br/>(:8080, 自动避让, 内嵌 ui/ & assets/)"]
        PEERS["PeerManager + /ws/peer<br/>(6 位配对 / Bearer / peers.json)"]
        FOLDER["folder_stream<br/>(TAR + 智能 zstd / Store-ZIP)"]
        DIALOG["dialog<br/>(IFileOpenDialog + WinRT Toast)"]
        TCP["TCP 音频直传服务<br/>(:8081 LAUD 协议)"]
        UDPA["UDP 极速音频广播<br/>(:8083 LAU2, 128帧/MTU安全)"]
        MIC["MicReceiverEngine<br/>(UDP :8084 LMIC -> cpal 输出)"]
        UDP["UDP 双向发现与信标<br/>(:8082, deviceId)"]
        AUDIO["AudioEngine<br/>(cpal WASAPI, 忽略瞬态 Xrun)"]
        CLIP["Win32 剪贴板监听<br/>(文本 + PNG/DIB + SHA-256 去重)"]
        STATS["传输速率与进度统计<br/>(AtomicU64 + ActiveTransfers)"]
        FS["SharedFiles/<br/>.part / .part_dir 原子落盘 + Range"]
        UPD["自更新模块<br/>(reqwest + GitHub Releases)"]
    end

    subgraph PeerPC["局域网其他电脑 (LanToolbox.exe)"]
        P2P["/ws/peer + /api/peers/incoming/*<br/>(Bearer 鉴权直传)"]
    end

    subgraph Mobile["手机端"]
        WEB["手机浏览器 (/)<br/>Material 3 + webkitdirectory TAR"]
        APK["LanToolbox.apk (v2.1 / M3)<br/>AudioStreamService + ToolboxSyncService"]
    end

    GH["GitHub Releases"]

    UI_PC <-->|REST / WebSocket| HTTP
    WEB <-->|REST / WebSocket| HTTP
    HTTP <--> PEERS
    HTTP <--> FOLDER
    HTTP --> DIALOG
    PEERS <-->|UDP Beacon/Discover| UDP
    PEERS <-->|Bearer WS / HTTP 流式直传| P2P
    AUDIO --> TCP
    AUDIO --> UDPA
    AUDIO --> HTTP
    CLIP <--> HTTP
    CLIP <--> PEERS
    STATS --> HTTP
    FS <--> HTTP
    FS <--> FOLDER
    TCP -->|Float32 PCM| APK
    UDPA -->|LAU2 32f/16i| APK
    APK -->|LMIC 48k 单声道| MIC
    HTTP <-->|/ws + /api/clipboard/image| APK
    APK <-->|UDP Broadcast| UDP
    UPD -.->|HTTPS 检查/下载| GH
```

## 2. 模块职责

| 模块 | 位置 | 职责 |
| :--- | :--- | :--- |
| 构建脚本（图标嵌入） | `build.rs` | 零额外依赖，在 Windows 目标自动定位 `rc.exe` 将 `assets/icon.ico` 编译为 `1 ICON` 资源链接进 `LanToolbox.exe` |
| 品牌图标资源 | `assets/` | `icon.png`（512×512 满版，Android `mipmap` 源）、`icon_rounded.png`（`/favicon.png` 与 Android 顶栏）、`icon.ico`（`/favicon.ico` 与 EXE 图标） |
| 入口与桌面窗口 | `src/main.rs` | 解析 CLI 参数（`-p`、`-t`、`--discover-port`、`-d`、`--data-dir`、`--browser`、`--headless`），探测空闲端口，启用 `ConnectInfo<SocketAddr>`，启动 Tokio 后端、`run_peer_ws_connector` 与 M3 浅色背景 WebView2 窗口 |
| 核心工具与测试 | `src/core.rs` | 常量（20MB 图片上限、8 张图片缓存、200MB 磁盘余量）、数据结构（扩展 `SharedFile` 与 `ClipboardItem`）、文件名清洗、IP 优先级、RFC 5987、二维码 SVG、SHA-256、常量时间比对、`make_secure_token`、`generate_pairing_code`、`is_safe_id`、`base64_encode` 与单元测试 |
| 共享状态与统计 | `src/state.rs` | 递归索引 `SharedFiles/`（跳过 `*.part`/`*.part_dir`）、剪贴板历史与有界 PNG 缓存（最多 8 张）、5 秒 TTL 哈希去重环、广播通道及实时传输速率统计 |
| P2P 对等管理 | `src/peers.rs` | 持久化 `device_id` 与原子写入 `peers.json`、UDP 在线设备表、6 位一次性配对状态机（120s TTL/上限 10/`MAX_PAIR_ATTEMPTS = 5`/incoming `code` 脱敏）、同步模式（`bidirectional`/`send_only`/`receive_only`/`paused`）、零依赖 RFC 6455 `/ws/peer` 自动重连客户端（含 `0x9`→`0xA` Pong）及剪贴板防回环转发 |
| 流式文件夹引擎 | `src/folder_stream.rs` | `CompressionMode`（`Auto`/`Off`/`On`，扩展名 + 未知文件抽样 `zstd` level 2 决策）、零临时文件流式 TAR 编码与安全解包（`.part_dir` RAII 清理、路径穿越/符号链接/保留名/深度与空间校验）、零临时文件 ZIP32/ZIP64 Store 流式写出（实时 CRC-32 + UTF-8） |
| 系统对话框与通知 | `src/dialog.rs` | 独立 STA 线程调用 COM `IFileOpenDialog`（`FOS_PICKFOLDERS`）选文件夹；非阻塞 WinRT Toast 接收通知（环境变量传参零注入，750ms 限频/最多 2 并发）；非 Windows 提供空桩 |
| 音频采集引擎 | `src/audio.rs` | `cpal` 0.18 WASAPI Loopback 独立线程（默认 `CHUNK_FRAMES = 128` 降低采集延迟），忽略瞬态 `ErrorKind::Xrun`/underrun/overrun，并回调线程直发 UDP `LAU2` |
| 手机麦克风接收 | `src/mic.rs` | 独立 UDP `8084` (`LMIC`) 接收线程 + `cpal` 输出线程（自动优先选中 `CABLE Input`），有界环形缓冲（≤ 80ms）防堆积 + 线性插值重采样 + 丢包率统计 |
| Win32 剪贴板 | `src/clipboard.rs` | 隐藏窗口注册 `AddClipboardFormatListener`（零轮询），优先 `CF_UNICODETEXT`，支持 `"PNG"` / `CF_DIBV5` / `CF_DIB` 双向转换（`png 0.18.1`，全零 Alpha 修正及尺寸/内存上限），配合 `HashRing(32)` 与 `GetClipboardSequenceNumber` 消除回环 |
| 网络与广播服务 | `src/net_services.rs` | UDP `8082` 双向发现（含 `udpAudioPort`/`micPort`）、UDP `8083` 极速音频订阅控制、TCP `8081` `LAUD` 音频服务、音频/麦克风状态与传输速率广播 |
| HTTP / WS 服务 | `src/web.rs` | `axum` 0.8 路由、内嵌 `ui/` 与 `assets/`、单文件 `.part` 与 `Range` 传输、文件夹 TAR/`zstd` 上传与 Store-ZIP 下载、剪贴板图片端点、全套 P2P 管理/配对、本机回环保护（`require_loopback`）与 Bearer 鉴权直传端点、`/ws`、`/ws/audio`、`/ws/peer` |
| 自更新 | `src/updater.rs` | GitHub Releases API 版本比对、严格来源域名白名单及带 `chcp 65001` 的延迟替换批处理脚本 |
| Material 3 界面 | `ui/style.css`、`ui/pc.html`、`ui/index.html` | Google Material Design 3 浅/深色主题（无暗色极光毛玻璃）、双端图标与主题开关、手机悬浮底栏导航、浏览器 `webkitdirectory` Store-TAR 编码上传、截图预览灯箱、PC 在线设备与 6 位配对弹窗 |
| Android 伴侣 App | `android/` | `versionCode="7"` / `versionName="2.2.0"`，保持 `package="com.lanaudio"`，支持 `UDP 无损(32f)` / `UDP 抗抖(16i)` / `TCP` 切换、`MicStreamService` 通话降噪/回声消除麦克风上行及剪贴板同步 |

## 3. 关键设计决策

1. **为什么文件夹上传走 TAR(+`zstd`) 而下载走 Store-ZIP？**
   - TAR 是顺序归档流，结合智能 `zstd`（level 2）可在多小文件场景显著降低传输耗时且无需落盘临时文件；浏览器与手机系统自带解压器原生支持 ZIP，采用零依赖 ZIP32/ZIP64 Store + bit 3 数据描述符 + bit 11 UTF-8 同样实现零临时文件流式输出与中文兼容。
2. **为什么 P2P 坚持「6 位配对码 + Bearer Token」而不是零鉴权局域网直连？**
   - 公共/办公 Wi-Fi 下存在不可信设备。通过单次 6 位配对码（120s TTL、接收端 `code` 脱敏且必须提交校验、5 次错误即作废、常量时间比对）交换 64 位十六进制随机 Bearer Token，所有 `/ws/peer` 与 `/api/peers/incoming/*` 入口强制鉴权（未授权 `401`、策略拒绝 `403`），本地特权端点强制 `require_loopback`（非回环 `403`），兼顾便捷配对与最小安全性。
3. **为什么同时使用 `originDeviceId`、SHA-256 `contentHash` 与本地去重环？**
   - 多机互相转发剪贴板（A → B → C → A）及 Win32 写入触发自身 `WM_CLIPBOARDUPDATE` 是局域网同步最易出现的死循环来源。四重防护（`GetClipboardSequenceNumber`、`HashRing(32)`、写入前 5s TTL `recent_clip_hashes`、以及 `originDeviceId` 绝不回推源端）可彻底消除文本与图片回环。
4. **为什么保持 `package="com.lanaudio"` 并升级至 `versionCode="3"`？**
   - 延续包名可使旧版 `LanAudio.apk` / v2.0 `LanToolbox.apk` 用户直接覆盖升级，保留已保存的 IP、端口、音量与电池优化白名单。
5. **为什么 `build.rs` 直接调用 `rc.exe` 而不引入图标构建 crate？**
   - 保持轻量与零冗余原则，在 Windows MSVC 开发机与 CI runner 上自带 Windows SDK `rc.exe` 即可嵌入图标，非 Windows 交叉检查则平滑跳过。
6. **为什么需要忽略 `cpal::ErrorKind::Xrun`？**
   - Windows WASAPI 在系统负载波动或音频缓冲切换时会产生瞬态 underrun/overrun 通知，此时采集流实际并未中断。将其降级为限频日志并在下一有效帧清除状态，避免误导用户认为音频已停止。
