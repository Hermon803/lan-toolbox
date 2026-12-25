@echo off
cd /d "%~dp0"
where cargo >nul 2>nul
if errorlevel 1 (
  echo [ERROR] cargo not found in PATH. Install Rust first.
  exit /b 1
)
cargo build --release
if errorlevel 1 (
  echo [ERROR] Rust release build failed.
  exit /b 1
)
if not exist dist mkdir dist
copy /Y "target\release\LanToolbox.exe" "dist\LanToolbox.exe" >nul
echo [OK] Built dist\LanToolbox.exe
