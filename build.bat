@echo off
cd /d "%~dp0"
".venv\Scripts\pyinstaller.exe" --noconfirm --clean --onefile --windowed --name "LanToolbox" --add-data "ui;ui" --hidden-import "pyaudiowpatch" --hidden-import "pyperclip" --hidden-import "qrcode" --hidden-import "qrcode.image.svg" --hidden-import "webview" app.py
