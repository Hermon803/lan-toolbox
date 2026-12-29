<div align="center">

<img src="assets/icon_rounded.png" width="96" height="96" alt="LAN Toolbox Icon" />

# LAN Toolbox

[![Release](https://img.shields.io/github/v/release/Hermon803/lan-toolbox?label=Release&color=0B57D0)](https://github.com/Hermon803/lan-toolbox/releases)
[![Build](https://img.shields.io/github/actions/workflow/status/Hermon803/lan-toolbox/ci.yml?branch=main&label=Build)](https://github.com/Hermon803/lan-toolbox/actions)
[![License](https://img.shields.io/badge/License-MIT-146C2E)](LICENSE)
![Platform](https://img.shields.io/badge/Platform-Windows%20%7C%20Android-146C2E)
![Engine](https://img.shields.io/badge/Engine-Rust-1F1F1F?logo=rust)
![Design](https://img.shields.io/badge/Design-Material%203-0B57D0)

[核心功能](#核心功能) · [快速开始](#快速开始) · [客户端对比](#客户端选择) · [常见问题](#常见问题) · [技术文档](#文档)

**轻量、高速的个人局域网工具箱**

让电脑与手机、电脑与电脑在同一 Wi-Fi 下即时互通剪贴板、高速互传大文件与文件夹，并低延迟收听电脑声音。

</div>

---

LAN Toolbox 由一个免安装的 **Windows 原生桌面端（约 3.5 MB）**、零安装的 **手机网页端** 以及轻量级 **Android 伴侣 App（约 140 KB）** 组成，全程走本地局域网直连，不依赖云端中转。

所有界面遵循 **Google Material Design 3** 设计规范，默认清爽浅色并支持深色切换；无论是传几十 GB 视频、包含大量小文件的项目目录，还是 `Ctrl+C` 同步文字与截图，都开箱即用。

## 核心功能

<table>
  <tr>
    <td width="25%" valign="top">
      <strong>📋 共享剪贴板</strong><br /><br />
      电脑端事件级瞬时捕获文字与 PNG 截图，双向同步至手机与已配对电脑；内置去重防回环与每设备独立同步开关。
    </td>
    <td width="25%" valign="top">
      <strong>📁 大文件与文件夹</strong><br /><br />
      不设 2GB 上限，支持断点续传、实时上下传速率与进度条；文件夹流式打包传输（智能 zstd / Store-ZIP），海量小文件不再卡顿。
    </td>
    <td width="25%" valign="top">
      <strong>🤝 电脑间直连</strong><br /><br />
      局域网自动发现或手动添加 IP，首次通过 6 位配对码建立信任令牌，配对后文件、文件夹与剪贴板免确认直达。
    </td>
    <td width="25%" valign="top">
      <strong>🎧 双向低延迟音频</strong><br /><br />
      电脑声音支持 UDP 极速（32f 无损 / 16i 抗抖）与 TCP 转发至手机后台锁屏收听；手机麦克风也可带降噪回传电脑（配合 VB-CABLE）。
    </td>
  </tr>
</table>

## 快速开始

1. 前往 [Releases](https://github.com/Hermon803/lan-toolbox/releases) 下载 **`LanToolbox.exe`**（Windows）与可选的 **`LanToolbox.apk`**（Android）。
2. 双击运行 **`LanToolbox.exe`**，首次启动若弹出防火墙提示，请允许访问局域网。
3. 选择连接方式：
   - **手机 ↔ 电脑**：连接同一 Wi-Fi，扫码即可使用网页端；需要后台音频与通知栏快捷复制请安装 `LanToolbox.apk`。
   - **电脑 ↔ 电脑**：双方运行 `LanToolbox.exe`，在「局域网在线电脑」中点击配对并核对 6 位配对码即可互通。

## 客户端选择

| 能力 | 电脑桌面端 (`LanToolbox.exe`) | 手机网页端 | Android App (`LanToolbox.apk`) |
| :--- | :---: | :---: | :---: |
| 文本 / 截图剪贴板 | ✅ 自动监听与写入 | ✅ 预览 / 点击复制 | ✅ 后台同步 / 通知快捷复制 / 保存截图 |
| 大文件 / 文件夹互传 | ✅ 原生流式 + 直传 | ✅ 上传与 ZIP 下载 | ↗ 一键打开网页互传 |
| 电脑音频转发 | ✅ 采集与热切换 | ✅ 前台收听 | ✅ 低延迟后台锁屏收听 |
| 电脑间 P2P 配对直传 | ✅ | — | — |
| 额外依赖 | 免安装单文件 | 零安装 | 约 140 KB，无广告 |

## 常见问题

<details>
<summary><strong>手机切出 App 后断开连接怎么办？</strong></summary>

部分国产系统（如荣耀 MagicOS、小米 HyperOS）仅关闭「电池优化」仍会冻结后台联网。请在 App 内点击 **「后台保活指引」**，在系统设置中将「应用启动管理」改为手动管理并开启自启动与后台活动，同时在多任务界面锁定应用卡片。
</details>

<details>
<summary><strong>局域网搜不到其他设备？</strong></summary>

请确认设备处于同一局域网（未开启路由器 AP 隔离或访客 Wi-Fi），并检查 Windows 防火墙是否放行 `LanToolbox.exe`。跨网段或公司网络下可在「局域网在线电脑」手动输入 `IP:端口` 添加。
</details>

<details>
<summary><strong>数据会经过公网吗？</strong></summary>

不会。剪贴板、文件、文件夹与音频全部在局域网内点对点传输，仅「检查更新」功能会访问 GitHub Releases API。
</details>

## 文档

- [v2.1 设计说明](docs/v2.1-design.md)
- [系统架构](docs/architecture.md)
- [通信协议与 API](docs/protocols.md)
- [开发构建、CI/CD 与自更新](docs/release-and-update.md)
