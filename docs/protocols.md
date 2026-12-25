# 通信协议与 API 规范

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

## 2. 局域网自动发现（UDP 端口 `8082`）

- 请求（手机广播至 `255.255.255.255:8082` 与子网定向广播地址）：`LAUD_DISCOVER`
- 响应（电脑单播回复至请求源地址，UTF-8 JSON）：

```json
{
  "magic": "LAUD",
  "name": "DESKTOP-XXXX",
  "tcpPort": 8081,
  "httpPort": 8080,
  "version": "2.0.0"
}
```

客户端直接使用 **UDP 响应包的源 IP** 作为连接地址，自动避开虚拟网卡（Docker / WSL / VPN / 代理 TUN）。`version` 字段为 v2.0 新增，向下兼容旧版客户端。

## 3. HTTP / WebSocket 接口（默认端口 `8080`）

### 页面与实时通道
- `GET /` — 手机端液态玻璃工具箱
- `GET /pc` — 电脑端液态玻璃控制台
- `GET /ui/style.css` — 统一液态玻璃样式表（编译期内嵌）
- `GET /ws` — 实时事件 WebSocket（文本 `"ping"` 会回复 `"pong"`）
  - `audio_status`：音频状态与峰值电平（约每 150ms 推送）
  - `clipboard`：`{ "type": "clipboard", "item": { "id", "text", "source", "created_at" } }`
  - `clipboard_cleared`：历史已清空
  - `files_updated`：文件列表发生变更
  - `transfer_stats`（v2.0 新增，仅传输活跃及归零时每 500ms 推送）：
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
- `GET /ws/audio` — 手机网页端音频流（首帧 JSON 配置，后续 Int16 PCM 二进制）

### 系统与自更新
- `GET /api/info[?ip=...]` — 获取版本、`engine: "rust"`、主机名、按优先级排序的局域网 IP、二维码 SVG、`diskFreeBytes`、音频状态与设备列表
- `GET /api/update/check` — 检查 GitHub Releases 最新版本
- `POST /api/update/apply` — 仅正式打包 `LanToolbox.exe` 可用，校验来源域名后下载并原地替换重启

### 剪贴板
- `GET /api/clipboard` — 获取历史记录（最多 30 条）
- `POST /api/clipboard` — `{ "text": "...", "source": "phone|pc" }`，写入系统剪贴板并广播
- `POST /api/clipboard/clear` — 清空历史记录

### 文件互传（不限单文件大小）
- `GET /api/files` — 获取共享文件列表
- `POST /api/files/upload?source=phone|pc[&uploadId=...&totalSize=...]` — Multipart 流式上传（字段名 `file`）。动态校验磁盘余量（预留 200MB 安全空间，不足返回 `507 Insufficient Storage`），先写 `.part` 临时文件再原子重命名
- `GET /api/files/download/{id}` — 流式下载（支持 RFC 5987 UTF-8 中文文件名与单段 HTTP `Range: bytes=start-end` 断点续传）
- `DELETE /api/files/{id}` — 删除文件
- `POST /api/files/open-folder` — 打开电脑端 `SharedFiles/` 目录

### 音频控制
- `POST /api/audio/toggle` — `{ "enabled": true|false }`
- `POST /api/audio/device` — `{ "deviceIndex": 0 }`（热切换采集设备）
