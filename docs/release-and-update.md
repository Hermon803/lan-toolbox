# CI/CD 与自更新说明

## 1. 持续集成（`.github/workflows/ci.yml`）

在每次 `push` 到 `main` 或发起 Pull Request 时自动运行：

- `py_compile` 语法检查
- `python -m unittest discover -s tests -v` 单元测试

## 2. 自动构建与发版（`.github/workflows/release.yml`）

当推送语义化版本标签（例如 `v1.0.0`、`v1.1.0`）时，GitHub Actions 并行执行：

1. **`build-windows` (`windows-latest`)**：安装 `requirements.txt` 与 `pyinstaller`，打包生成 `LanToolbox.exe`。
2. **`build-android` (`ubuntu-latest`)**：配置 JDK 17 + Android SDK 34，执行 `android/build.sh` 编译并签名 `LanAudio.apk`。
3. **`release` (`ubuntu-latest`)**：收集上述两个构建产物，自动创建对应 Tag 的 GitHub Release 并生成 Release Notes。

发版命令示例：

```bash
git tag v1.0.0
git push origin v1.0.0
```

## 3. 客户端自更新机制

电脑端 `LanToolbox.exe` 内置轻量自更新逻辑：

1. 点击右上角 **`vX.Y.Z · 检查更新`**，调用 `GET /api/update/check` 请求 GitHub Releases API。
2. 对比 `APP_VERSION` 与最新 Release 的 `tag_name`。
3. 用户确认更新后，`POST /api/update/apply` 校验下载地址仅允许 `github.com` / `objects.githubusercontent.com`。
4. 后台下载新版为 `LanToolbox.exe.new`，生成 `_lan_toolbox_update.bat`（等待当前 PID 退出 → 原子替换 EXE → 启动新版 → 自删除脚本），优雅退出当前进程完成无缝升级。
