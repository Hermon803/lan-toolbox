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
  "httpPort": 8080
}
```

客户端应直接使用 **UDP 响应包的源 IP** 作为连接地址，以自动避开电脑上的虚拟网卡（Docker / WSL / VPN / 代理 TUN）。

## 3. HTTP / WebSocket 接口（默认端口 `8080`）

### 页面与实时通道
- `GET /` — 手机端液态玻璃工具箱
- `GET /pc` — 电脑端液态玻璃控制台
- `GET /ws` — 实时事件 WebSocket（`audio_status`、`clipboard`、`clipboard_cleared`、`files_updated`）
- `GET /ws/audio` — 手机网页端音频流（首帧 JSON 配置，后续 Int16 PCM 二进制）

### 系统与自更新
- `GET /api/info[?ip=...]` — 获取版本、主机名、按优先级排序的局域网 IP、二维码 SVG、音频状态与设备列表
- `GET /api/update/check` — 检查 GitHub Releases 最新版本
- `POST /api/update/apply` — 仅限打包 EXE 模式，下载指定 Release 资产并调度原地替换重启

### 剪贴板
- `GET /api/clipboard` — 获取历史记录
- `POST /api/clipboard` — `{ "text": "...", "source": "phone|pc" }`，写入系统剪贴板并广播
- `POST /api/clipboard/clear` — 清空历史记录

### 文件互传
- `GET /api/files` — 获取共享文件列表
- `POST /api/files/upload?source=phone|pc` — Multipart 流式上传（字段名 `file`）
- `GET /api/files/download/{id}` — 流式下载（UTF-8 中文文件名）
- `DELETE /api/files/{id}` — 删除文件
- `POST /api/files/open-folder` — 打开电脑端 `SharedFiles/` 目录

### 音频控制
- `POST /api/audio/toggle` — `{ "enabled": true|false }`
- `POST /api/audio/device` — `{ "deviceIndex": 17 }`（热切换采集设备）
