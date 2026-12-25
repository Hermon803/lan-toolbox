# CI/CD、开发环境与自更新说明

## 1. 本地开发环境要求

### 电脑端（Rust）
1. **Rust 工具链**（`stable-x86_64-pc-windows-msvc`）
   - 推荐安装目录：`H:\Software\Rust`
   - 全局（用户级）环境变量：
     - `RUSTUP_HOME=H:\Software\Rust\rustup`
     - `CARGO_HOME=H:\Software\Rust\cargo`
     - 将 `H:\Software\Rust\cargo\bin` 加入 `PATH`
2. **MSVC 链接器与 Windows SDK**（`Microsoft.VisualStudio.2022.BuildTools`）
   - 编译 `x86_64-pc-windows-msvc` 目标（含 `wry` WebView2 与 WASAPI）必需。
   - 推荐在**管理员 PowerShell** 中安装至 `H:\Software\VSBuildTools`：
     ```powershell
     winget install --id Microsoft.VisualStudio.2022.BuildTools --override "--quiet --wait --norestart --installPath H:\Software\VSBuildTools --add Microsoft.VisualStudio.Workload.VCTools --includeRecommended"
     ```
     （注：VS Installer 与部分 Windows SDK 共享组件仍会少量占用系统盘。）

### Android 伴侣 App（`LanToolbox.apk`）
- 本机只需复用 Docker 镜像 `android-builder:34`（无需安装 Android Studio 或 Gradle）：
  ```powershell
  docker run --rm -v "${PWD}/android:/workspace" android-builder:34 bash /workspace/build.sh /workspace /workspace/LanToolbox.apk
  ```

## 2. 持续集成（`.github/workflows/ci.yml`）

在每次 `push` 到 `main` 或发起 Pull Request 时并行运行：

- **`rust-test` (`windows-latest`)**：`cargo check --all-targets` + `cargo test --verbose`
- **`android-build` (`ubuntu-latest`)**：编译并签名 `LanToolbox.apk`

## 3. 自动构建与发版（`.github/workflows/release.yml`）

当推送语义化版本标签（例如 `v2.0.0`、`v2.1.0`）时，GitHub Actions 并行执行：

1. **`build-windows` (`windows-latest`)**：运行 `cargo test` 并执行 `cargo build --release`，产出 `dist/LanToolbox.exe`。
2. **`build-android` (`ubuntu-latest`)**：配置 JDK 17 + Android SDK 34，执行 `android/build.sh` 编译并签名 `LanToolbox.apk`。
3. **`release` (`ubuntu-latest`)**：收集上述两个构建产物并发布到对应 Tag 的 GitHub Release。

发版命令示例：

```bash
git tag v2.0.0
git push origin v2.0.0
```

> **Android 升级兼容提示**：`LanToolbox.apk` 延续使用包名 `com.lanaudio`（`versionCode="2"`，`versionName="2.0"`），旧版 `LanAudio.apk` 用户可直接覆盖安装升级，不会丢失已保存的 IP、端口与电池优化设置。

## 4. 客户端自更新机制

电脑端 `LanToolbox.exe` 内置轻量自更新逻辑（`src/updater.rs`）：

1. 点击右上角 **`vX.Y.Z · 检查更新`**，调用 `GET /api/update/check` 请求 GitHub Releases API。
2. 对比 `Cargo.toml` 的 `APP_VERSION` 与最新 Release 的 `tag_name`。
3. 用户确认更新后，`POST /api/update/apply` 校验下载地址仅允许 `https://github.com/` 与 `https://objects.githubusercontent.com/`。
4. 异步流式下载新版为 `LanToolbox.exe.new`，生成含 `chcp 65001` 的 `_lan_toolbox_update.bat`（等待当前 PID 退出 → 原子替换 EXE → 启动新版 → 自删除脚本），优雅退出完成无缝升级。
