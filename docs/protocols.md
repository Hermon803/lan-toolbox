# 通信协议与 API 规范（v2.2.0）

## 1. 音频原生 TCP 协议（端口 `8081`）

### 握手头（服务端连接建立后立即发送，固定 16 字节，小端序 `<4sIHHHH`）

| 偏移 | 长度 | 类型 | 字段 | 说明 |
| :--- | :--- | :--- | :--- | :--- |
| 0 | 4 | `bytes` | `magic` | 固定 `b"LAUD"` |
| 4 | 4 | `uint32` | `sampleRate` | 采样率（如 `48000`） |
| 8 | 2 | `uint16` | `channels` | 声道数（`1` 或 `2`） |
| 10 | 2 | `uint16` | `encoding` | `1` = Int16 PCM，`3` = Float32 PCM |
| 12 | 2 | `uint16` | `frameBytes` | 每采样帧字节数（双声道 Float32 为 `8`） |
| 14 | 2 | `uint16` | `reserved` | 保留字段，固定 `0` |

### 音频帧 / 心跳包

- 帧头：`uint32` 小端序 `payloadLen`。
- 若 `payloadLen == 0`：心跳保活包（电脑静音期间每 2 秒发送一次），无后续载荷。
- 若 `payloadLen > 0`：紧随 `payloadLen` 字节的原始交错 PCM 音频数据。

## 1.5 UDP 极速音频协议（端口 `8083`，v2.2 新增）

无队头阻塞，专为局域网 Wi-Fi / 游戏低延迟优化；单包 PCM 载荷严格切分 **≤ 1024 字节**（整包 ≤ 1040B，远低于 1500 MTU，避免 IP 分片）。

### 客户端订阅（每 1.5 秒续约，服务端 5 秒未收到自动过期）
- `LAUD_SUB:32F` — 订阅 32-bit Float 无损 PCM（约 3.07 Mbps @ 48kHz 2ch）
- `LAUD_SUB:16I` — 订阅 16-bit Int 抗抖 PCM（约 1.54 Mbps @ 48kHz 2ch，带宽减半）
- `LAUD_UNSUB` — 主动取消订阅

### 音频数据包（固定 16 字节头，小端序 `<4sIIHH`）

| 偏移 | 长度 | 类型 | 字段 | 说明 |
| :--- | :--- | :--- | :--- | :--- |
| 0 | 4 | `bytes` | `magic` | 固定 `b"LAU2"` |
| 4 | 4 | `uint32` | `seq` | 递增包序号（客户端丢弃乱序旧包与重复包） |
| 8 | 4 | `uint32` | `sampleRate` | 采样率（如 `48000`） |
| 12 | 2 | `uint16` | `channels` | 声道数（`1` 或 `2`） |
| 14 | 2 | `uint16` | `encoding` | `1` = Int16 PCM，`3` = Float32 PCM |

## 1.6 手机麦克风上行 UDP 协议（端口 `8084`，v2.2 新增）

### 语音数据包（固定 12 字节头，小端序 `<4sIHH`）

| 偏移 | 长度 | 类型 | 字段 | 说明 |
| :--- | :--- | :--- | :--- | :--- |
| 0 | 4 | `bytes` | `magic` | 固定 `b"LMIC"` |
| 4 | 4 | `uint32` | `seq` | 递增包序号（服务端丢弃乱序旧包并统计丢包） |
| 8 | 2 | `uint16` | `sampleRate` | 采样率（优先 `48000`，回退 `16000`） |
| 10 | 2 | `uint16` | `channels` | 声道数（默认 `1` 单声道） |
| 12 | N | `bytes` | `payload` | 原始 `Int16` 小端 PCM 数据（48kHz 256 帧 = 512B/包） |

- 停止推流控制包：`LMIC_STOP`（服务端 3 秒无包也会自动归零电平与活跃状态）。
- 电脑端 `MicReceiverEngine` 支持线性插值重采样与单/双声道映射，自动优先选中 `CABLE Input`（VB-CABLE 虚拟声卡）。

## 2. 局域网自动发现（UDP 端口 `8082`，可通过 `--discover-port` 覆盖）

- 主动探测请求（广播至 `255.255.255.255:8082` 与子网定向广播地址）：`LAUD_DISCOVER`
- 响应与主动信标（单播回复请求源或周期广播，UTF-8 JSON）：

```json
{
  "magic": "LAUD",
  "deviceId": "a1b2c3d4...",
  "name": "DESKTOP-XXXX",
  "tcpPort": 8081,
  "udpAudioPort": 8083,
  "micPort": 8084,
  "httpPort": 8080,
  "version": "2.2.0"
}
```

- v2.1 行为：
  - 电脑端启动时及每 **5 秒** 主动发送一次信标 JSON，每 **15 秒** 主动发送一次 `LAUD_DISCOVER` 探测。
  - 被动收到其他电脑信标时，忽略自身 `deviceId` 与无效 `httpPort`，以 **UDP 包源 IP** 注册/刷新在线电脑表（在线窗口 `25s`）。
  - Android 客户端继续使用 UDP 响应源 IP 自动避开虚拟网卡（Docker / WSL / VPN / TUN），`deviceId` 字段向下兼容旧版 App。

## 3. HTTP / WebSocket 接口（默认端口 `8080`）

### 页面、静态资源与图标
- `GET /` — 手机端 Material 3 工具箱（编译期内嵌）
- `GET /pc` — 电脑端 Material 3 控制台（编译期内嵌）
- `GET /ui/style.css` — 统一 Material 3 样式表（编译期内嵌，`Cache-Control: no-store`）
- `GET /favicon.ico` — 多分辨率应用图标（`image/x-icon`，`assets/icon.ico`）
- `GET /favicon.png` — 圆角应用图标（`image/png`，`assets/icon_rounded.png`）

### 实时通道
- `GET /ws[?role=mobile|app|sync]` — 前端与 Android `ToolboxSyncService` 实时事件 WebSocket（文本 `"ping"` 回复 `"pong"`）。移动端/同步服务传入 `?role=mobile` 时服务端跳过 `audio_status` 高频推送以显著降低后台待机耗电。
  - `audio_status`：`{ "type": "audio_status", "audio": { ... } }`（约每 150ms 推送；含 `udpClients`）
  - `mic_status`（v2.2 新增）：`{ "type": "mic_status", "mic": { ... } }`（约每 150ms 推送；`?role=mobile|app|sync` 跳过以省电）
  - `clipboard`：`{ "type": "clipboard", "item": ClipboardItem }`（支持 `kind: "text" | "image"`）
  - `clipboard_cleared`：剪贴板历史已清空
  - `files_updated`：文件或文件夹列表发生变更
  - `transfer_stats`（传输活跃及归零时每 500ms 推送）：
    ```json
    {
      "type": "transfer_stats",
      "uploadBps": 44236800,
      "downloadBps": 19500000,
      "activeTransfers": [
        {
          "id": "pc-...",
          "name": "movie.mkv",
          "direction": "upload",
          "transferred": 524288000,
          "total": 4294967296,
          "bps": 44236800
        }
      ]
    }
    ```
  - `peers_updated`（v2.1 新增）：在线/已配对电脑列表或状态变更
  - `pair_request`（v2.1 新增）：`{ "type": "pair_request", "pair": PendingPairView }`
  - `pair_resolved`（v2.1 新增）：`{ "type": "pair_resolved", "sessionId": "...", "peerId": "...", "accepted": true }`
- `GET /ws/audio` — 手机网页端音频流（首帧 JSON 配置 `{"type":"config","sampleRate":48000,"channels":2}`，后续 Int16 PCM 二进制）

### 系统与自更新
- `GET /api/info[?ip=...]` — 返回版本（`"2.2.0"`）、`engine: "rust"`、`repo`、`deviceId`、`hostname`、`ips`、`primaryIp`、`httpPort`、`tcpPort`、`udpAudioPort`、`micPort`、`discoverPort`、`mobileUrl`、`qrSvg`、`sharedDir`、`diskFreeBytes`、音频状态与设备列表、麦克风状态与输出设备列表
- `GET /api/update/check` — 检查 GitHub Releases 最新版本
- `POST /api/update/apply` — 仅正式打包 `LanToolbox.exe` 可用，校验来源域名后下载并原地替换重启

### 剪贴板（文本 + PNG 截图，≤ 20MB）

`ClipboardItem` 数据结构：

```json
{
  "id": "c9f1...",
  "text": "",
  "source": "pc",
  "created_at": 1735116000.5,
  "kind": "image",
  "mime": "image/png",
  "contentHash": "e3b0c44298fc1c14...",
  "originDeviceId": "a1b2c3d4...",
  "imageId": "img-9a8b...",
  "imageSize": 182405
}
```

- 文本条目：`kind: "text"`，`mime: "text/plain;charset=utf-8"`，`contentHash` 为换行归一化（`\r\n`/`\r` → `\n`）后的小写 SHA-256，不含 `imageId` / `imageSize`。
- 图片条目：`kind: "image"`，`mime: "image/png"`，`text` 固定为 `""`，`contentHash` 为 PNG 原始字节小写 SHA-256，内存最多缓存 **8 张**（`MAX_CLIPBOARD_IMAGE_HISTORY`）。
- 端点：
  - `GET /api/clipboard` — `{ "items": [ClipboardItem, ...] }`（最多 30 条）
  - `POST /api/clipboard` — `{ "text": "...", "source": "phone|pc" }`，写入系统剪贴板、广播 `/ws` 并转发至可发送的已配对电脑；重复内容返回 `{ "ok": true, "duplicate": true }`
  - `POST /api/clipboard/clear` — 清空历史与截图缓存
  - `GET /api/clipboard/image/{id}`（v2.1 新增）— 返回缓存的 `image/png` 字节（校验 `is_safe_id`、`Cache-Control: private, max-age=3600`、`X-Content-Type-Options: nosniff`；非法 ID 返回 `400`，过期/缺失返回 `404`）。Android 收到 `kind == "image"` 时拉取 `http://{host}:{httpPort}/api/clipboard/image/{item.imageId}`

### 文件与文件夹互传（不限单文件大小）

`SharedFile` 数据结构（`stored_name` 不序列化）：

```json
{
  "id": "f1a2...",
  "name": "project_docs",
  "size": 10485760,
  "source": "peer",
  "created_at": 1735116000.5,
  "isDir": true,
  "fileCount": 42,
  "totalBytes": 10485760
}
```

对于文件夹，`size == totalBytes`、`isDir: true`。

- `GET /api/files` — 获取共享文件与文件夹列表（递归加载 `SharedFiles/`，跳过 `*.part` 与 `*.part_dir`）
- `POST /api/files/upload?source=phone|pc[&uploadId=...&totalSize=...]` — Multipart 流式上传（字段名 `file`）。上传前与每写入 32MB 时校验磁盘余量（预留 200MB 安全空间，不足返回 `507 Insufficient Storage`），先写 `.part` 临时文件再原子重命名
- `POST /api/local/pick-folder`（v2.1 新增，**仅限本机回环，非回环返回 `403`**）— 弹出电脑端原生目录选择对话框（STA 线程 `IFileOpenDialog`），返回 `{ "ok": true, "path": "...", "name": "...", "fileCount": 42, "totalBytes": 10485760 }`；取消返回 `{ "ok": false, "cancelled": true }`
- `POST /api/folders/upload?source=phone|pc|peer&name=<folder>&compression=auto|on|off[&uploadId=...&totalSize=...]`（v2.1 新增）— 接收原始 TAR 或 TAR+`zstd` 请求体。仅在 `Content-Encoding: zstd` 或 `Content-Type` 含 `zstd` 时给出解压提示，否则通过嗅探魔数 `28 B5 2F FD` 自动判定（兼容浏览器 `webkitdirectory` 发送未压缩 Store-TAR）。安全解包至 `.part_dir` 后原子重命名，返回 `{ "ok": true, "file": SharedFile, "uploaded": [SharedFile] }`；空间不足返回 `507`，非法路径/归档返回 `400`
- `GET /api/files/download/{id}` — 文件流式下载（支持 RFC 5987 UTF-8 文件名与单段 HTTP `Range: bytes=start-end` 断点续传）；若条目为文件夹则自动委派 Store-ZIP 流式导出
- `GET /api/files/download-folder/{id}`（v2.1 新增）— 零临时文件流式输出 **ZIP32/ZIP64 Store (method 0)**（`application/zip`，bit 3 数据描述符实时 CRC-32，bit 11 UTF-8 中文名），条目非文件夹返回 `400`
- `DELETE /api/files/{id}` — 删除文件或递归删除文件夹（`remove_dir_all`）
- `POST /api/files/open-folder` — 打开电脑端 `SharedFiles/` 目录

### 音频与麦克风控制
- `POST /api/audio/toggle` — `{ "enabled": true|false }`
- `POST /api/audio/device` — `{ "deviceIndex": 0 }`（热切换采集设备）
- `GET /api/mic`（v2.2 新增）— `{ "mic": MicStatus, "devices": [MicOutputDeviceInfo, ...] }`
- `POST /api/mic/toggle`（v2.2 新增）— `{ "enabled": true|false }`
- `POST /api/mic/device`（v2.2 新增）— `{ "deviceIndex": 0 }`（热切换输出设备，推荐 `CABLE Input`）

## 4. P2P 对等电脑、配对与鉴权传输协议（v2.1 新增）

### 同步模式（`syncMode`）

| 值 | 外发剪贴板 | 接收剪贴板 | 接收文件 / 文件夹 |
| :--- | :---: | :---: | :---: |
| `bidirectional`（默认） | 允许 | 允许 | 允许 |
| `send_only` | 允许 | 拒绝（`403`） | 允许 |
| `receive_only` | 拒绝 | 允许 | 允许 |
| `paused` | 拒绝 | 拒绝（`403`） | 拒绝（`403`） |

### 本地控制端点（供 `/pc` 控制台调用）

- `GET /api/peers` — 返回设备视图（**绝不暴露 `token`**；`direction: "incoming"` 的待配对条目中 `code` 始终脱敏为 `""`）：
  ```json
  {
    "selfDevice": { "deviceId": "...", "name": "...", "httpPort": 8080, "tcpPort": 8081, "version": "2.1.0" },
    "peers": [
      {
        "peerId": "...", "name": "OFFICE-PC", "host": "192.168.1.20", "port": 8080,
        "tcpPort": 8081, "version": "2.1.0", "online": true, "paired": true,
        "connected": true, "syncMode": "bidirectional", "discovered": true,
        "manual": false, "lastSeen": 1735116000.5
      }
    ],
    "pendingPairs": [
      {
        "sessionId": "...", "peerId": "...", "name": "OFFICE-PC", "host": "192.168.1.20",
        "port": 8080, "code": "", "direction": "incoming", "expiresAt": 1735116120.5
      }
    ]
  }
  ```
- `POST /api/peers/add` — `{ "address": "192.168.1.20:8080" }` 或 `{ "host": "...", "port": 8080, "name"?: "..." }` → 探测对端 `/api/info` 并保存，返回 `{ "ok": true, "peer": PeerView }`
- `POST /api/peers/pair/request` — `{ "peerId"?: "...", "host"?: "...", "port"?: 8080 }` → 生成 6 位配对码（120s TTL，最多 10 个待配对会话）并调用对端 `pair/incoming`，返回 `{ "ok": true, "pair": PendingPairView }`（`outgoing` 视图含 6 位 `code`）
- `POST /api/peers/pair/respond`（**仅限本机回环，非回环返回 `403`**）— `{ "sessionId": "...", "accept": true|false, "code": "482910" }` → `accept: true` 时**必填** 6 位 ASCII 数字 `code` 并经常量时间比对（缺失/为空/错误返回 `400`，连续错误 **5 次**即作废会话）；通过后签发 64 位十六进制 CSPRNG Bearer Token 并回调发起方 `pair/complete`，返回 `{ "ok": true, "accepted": true, "peer"?: PeerView }`
- `POST /api/peers/{id}/mode` — `{ "syncMode": "bidirectional|send_only|receive_only|paused" }` → `{ "ok": true, "peer": PeerView }`
- `DELETE /api/peers/{id}` — 向在线对端发送 `unpair` 并移除/撤销本地令牌，返回 `{ "ok": true }`
- `POST /api/peers/send-folder`（**仅限本机回环，非回环返回 `403`**）— `{ "peerId": "...", "path": "C:\\...", "compression"?: "auto|on|off" }` → 零临时文件流式推送至对端 `POST /api/peers/incoming/folder`，返回 `{ "ok": true, "file": SharedFile, "stats": { "fileCount": 42, "totalBytes": 10485760 }, "compressed": true }`
- `POST /api/peers/send-file`（**仅限本机回环，非回环返回 `403`**）— `{ "peerId": "...", "fileId"?: "...", "path"?: "..." }`（若目标为目录则自动委派 `send-folder`）→ 流式推送至对端 `POST /api/peers/incoming/file`，返回 `{ "ok": true, "file": SharedFile }`

### 配对握手端点（对端间调用）

- `POST /api/peers/pair/incoming` — `{ "sessionId", "deviceId", "name"?, "httpPort", "tcpPort"?, "version"?, "code" }`（对端 host 取自连接源地址 `ConnectInfo<SocketAddr>`；响应与通知均不回显/暴露 `code`），返回 `{ "ok": true, "pair": PendingPairView }` 或 `400`
- `POST /api/peers/pair/complete` — `{ "sessionId", "deviceId"?, "name"?, "httpPort"?, "tcpPort"?, "version"?, "code", "accept": bool, "token"? }`（常量时间比对单次消费会话，连续错误 **5 次**即作废会话，`token` 长度需 ≥ 32），返回 `{ "ok": true, "accepted", "deviceId", "name", "tcpPort", "version" }` 或 `403`

### 鉴权保护的对端实时通道（`/ws/peer`）

- 升级握手必须携带有效令牌：`Authorization: Bearer <token>` 或查询参数 `?token=<token>`，否则返回 **`401 Unauthorized`**。
- 文本 JSON 消息（单帧上限 2MB，每 15 秒发送 `ping`；收到 WebSocket 控制帧 Ping `0x9` 时回复 RFC 6455 Pong `0xA` 并回显载荷）：
  - `hello`：`{ "type": "hello", "deviceId", "name", "httpPort", "tcpPort", "version", "syncMode" }`
  - `ping` / `pong`：`{ "type": "ping" }` / `{ "type": "pong" }`
  - `clipboard`（仅文本）：`{ "type": "clipboard", "kind": "text", "text", "mime", "contentHash", "originDeviceId", "createdAt" }`
  - `unpair`：`{ "type": "unpair", "deviceId" }`（收到后清理本地配对关系）

### 鉴权保护的对端直传端点

以下接口一律校验 **`Authorization: Bearer <token>`**（缺失或无效返回 **`401`**），并按该对端本地 `syncMode` 执行权限检查（不符合返回 **`403`**）：

- `POST /api/peers/incoming/clipboard`
  - `Content-Type: application/json`（上限 2MB）：`{ "text": "...", "originDeviceId"?: "..." }`；`syncMode` 不允许接收剪贴板时返回 `403`。
  - `Content-Type: image/png`（原始 PNG 字节，上限 **20MB**，超限返回 **`413`**）：校验 PNG 魔数 `\x89PNG\r\n\x1a\n`；支持可选请求头 `X-Origin-Device-Id` 与 `X-Content-Hash`（若提供则校验 SHA-256 一致，否则 `400`）。写入系统剪贴板并弹出通知。
  - 若 `originDeviceId == self.device_id` 或命中去重哈希，返回 `{ "ok": true, "duplicate": true }`。
- `POST /api/peers/incoming/file[?name=<name>&totalSize=<n>]`
  - 支持 `multipart/form-data`（字段 `file`）或原始二进制流（`application/octet-stream`）；`paused` 返回 `403`，磁盘不足返回 `507`。完成后免确认落盘并触发系统通知。
- `POST /api/peers/incoming/folder?name=<folder>[&totalSize=<n>&compression=auto|on|off]`
  - 原始 TAR 或 TAR+`zstd` 流（逻辑同 `POST /api/folders/upload`）；`paused` 返回 `403`，磁盘不足返回 `507`。完成后免确认落盘并触发系统通知。
