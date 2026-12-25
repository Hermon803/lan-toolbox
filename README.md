# LAN Toolbox

轻量级局域网小工具箱，集 **双向共享剪贴板**、**局域网文件互传**、**电脑音频低延迟转发** 于一体。

## 特性

- **液态玻璃（Liquid Glass）UI**：动态极光背景 + 磨砂毛玻璃卡片，调用系统 WebView2 渲染，单文件 EXE 仅约 **13 MB**。
- **手机零安装**：扫码或打开局域网地址即可同步剪贴板、互传文件、收听音频。
- **低延迟音频 App**：内置 `android/` 原生安卓客户端（`LanAudio.apk`），支持前台服务后台保活、锁屏不断连、48kHz / 32-bit Float 无损直传、UDP 自动搜索电脑。
- **端口冲突保护**：启动时自动避让已被占用的端口，避免黑屏 `Not Found`。
- **一键自更新**：对接 GitHub Releases，电脑端点击右上角「检查更新」即可自动下载并重启升级。

## 快速使用

1. 前往 [Releases](https://github.com/Hermon803/lan-toolbox/releases) 下载 `LanToolbox.exe`（Windows）与可选的 `LanAudio.apk`（Android）。
2. 双击运行 `LanToolbox.exe`（首次运行若弹出防火墙提示，请允许访问）。
3. 手机与电脑连接同一 Wi-Fi，扫码即可使用。

更多开发与架构详情请参阅：

- [系统架构](docs/architecture.md)
- [通信协议与 API](docs/protocols.md)
- [CI/CD 与自更新说明](docs/release-and-update.md)
- [开发规范 (AGENTS.md)](AGENTS.md)
