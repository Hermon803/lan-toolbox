use std::path::{Path, PathBuf};

#[cfg(windows)]
mod win {
    use super::*;
    use std::ffi::c_void;
    use std::os::windows::process::CommandExt;
    use std::process::{Command, Stdio};
    use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
    use std::time::{SystemTime, UNIX_EPOCH};
    use windows::Win32::System::Com::{
        CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx,
        CoTaskMemFree, CoUninitialize,
    };
    use windows::Win32::UI::Shell::{
        FOS_FORCEFILESYSTEM, FOS_PATHMUSTEXIST, FOS_PICKFOLDERS, FileOpenDialog, IFileOpenDialog,
        SIGDN_FILESYSPATH,
    };
    use windows::core::PCWSTR;

    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    const MAX_ACTIVE_TOASTS: usize = 2;
    const TOAST_MIN_INTERVAL_MS: u64 = 750;

    static ACTIVE_TOASTS: AtomicUsize = AtomicUsize::new(0);
    static LAST_TOAST_MS: AtomicU64 = AtomicU64::new(0);

    struct ComGuard(bool);

    impl Drop for ComGuard {
        fn drop(&mut self) {
            if self.0 {
                unsafe { CoUninitialize() };
            }
        }
    }

    struct ToastSlotGuard;

    impl Drop for ToastSlotGuard {
        fn drop(&mut self) {
            ACTIVE_TOASTS.fetch_sub(1, Ordering::Relaxed);
        }
    }

    fn now_ms() -> u64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0)
    }

    fn truncate_chars(input: &str, max_chars: usize) -> String {
        input.chars().take(max_chars).collect()
    }

    pub fn pick_folder() -> Option<PathBuf> {
        // 在独立 STA 线程中运行 COM 对话框，避免与 Tokio MTA 或 tao 消息循环冲突
        std::thread::Builder::new()
            .name("win32-folder-picker".to_string())
            .spawn(|| unsafe {
                let hr = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
                let _com = ComGuard(hr.is_ok());

                let dialog: IFileOpenDialog =
                    CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER).ok()?;
                let opts = dialog.GetOptions().unwrap_or_default();
                dialog
                    .SetOptions(opts | FOS_PICKFOLDERS | FOS_FORCEFILESYSTEM | FOS_PATHMUSTEXIST)
                    .ok()?;

                let title: Vec<u16> = "选择要发送的文件夹\0".encode_utf16().collect();
                let _ = dialog.SetTitle(PCWSTR(title.as_ptr()));

                dialog.Show(None).ok()?;
                let item = dialog.GetResult().ok()?;
                let pwstr = item.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
                let path_str = pwstr.to_string().ok();
                CoTaskMemFree(Some(pwstr.0 as *const c_void));

                path_str.filter(|s| !s.trim().is_empty()).map(PathBuf::from)
            })
            .ok()?
            .join()
            .ok()
            .flatten()
    }

    pub fn notify_received(title: &str, body: &str, open_path: Option<&Path>) {
        let now = now_ms();
        let prev = LAST_TOAST_MS.load(Ordering::Relaxed);
        if now.saturating_sub(prev) < TOAST_MIN_INTERVAL_MS {
            return;
        }
        if LAST_TOAST_MS
            .compare_exchange(prev, now, Ordering::Relaxed, Ordering::Relaxed)
            .is_err()
        {
            return;
        }
        if ACTIVE_TOASTS.fetch_add(1, Ordering::Relaxed) >= MAX_ACTIVE_TOASTS {
            ACTIVE_TOASTS.fetch_sub(1, Ordering::Relaxed);
            return;
        }

        let safe_title = truncate_chars(title, 120);
        let safe_body = truncate_chars(body, 240);
        let safe_path = open_path
            .and_then(|p| p.to_str())
            .map(|s| s.to_string())
            .unwrap_or_default();

        // 常量脚本 + 环境变量传参，彻底避免文件名/设备名引起的 PowerShell 注入
        const TOAST_SCRIPT: &str = r#"
$ErrorActionPreference = 'SilentlyContinue'
$title = [System.Security.SecurityElement]::Escape($env:LAN_TB_TITLE)
$body = [System.Security.SecurityElement]::Escape($env:LAN_TB_BODY)
$launch = ''
if ($env:LAN_TB_OPEN_PATH -and (Test-Path -LiteralPath $env:LAN_TB_OPEN_PATH)) {
    $uri = [System.Security.SecurityElement]::Escape(([System.Uri]::new($env:LAN_TB_OPEN_PATH)).AbsoluteUri)
    $launch = " launch=`"$uri`" activationType=`"protocol`""
}
[Windows.UI.Notifications.ToastNotificationManager, Windows.UI.Notifications, ContentType = WindowsRuntime] > $null
[Windows.Data.Xml.Dom.XmlDocument, Windows.Data.Xml.Dom.XmlDocument, ContentType = WindowsRuntime] > $null
$xml = New-Object Windows.Data.Xml.Dom.XmlDocument
$xml.LoadXml("<toast$launch><visual><binding template=`"ToastGeneric`"><text>$title</text><text>$body</text></binding></visual></toast>")
$toast = New-Object Windows.UI.Notifications.ToastNotification $xml
$aumid = '{1AC14E77-02E7-4E5D-B744-2EB1AE5198B7}\WindowsPowerShell\v1.0\powershell.exe'
[Windows.UI.Notifications.ToastNotificationManager]::CreateToastNotifier($aumid).Show($toast)
"#;

        let spawned = std::thread::Builder::new()
            .name("win32-toast".to_string())
            .spawn(move || {
                let _guard = ToastSlotGuard;
                let mut cmd = Command::new("powershell.exe");
                cmd.args([
                    "-NoProfile",
                    "-NonInteractive",
                    "-WindowStyle",
                    "Hidden",
                    "-ExecutionPolicy",
                    "Bypass",
                    "-Command",
                    TOAST_SCRIPT,
                ])
                .env("LAN_TB_TITLE", &safe_title)
                .env("LAN_TB_BODY", &safe_body)
                .env("LAN_TB_OPEN_PATH", &safe_path)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .creation_flags(CREATE_NO_WINDOW);
                let _ = cmd.status();
            });
        if spawned.is_err() {
            ACTIVE_TOASTS.fetch_sub(1, Ordering::Relaxed);
        }
    }
}

#[cfg(windows)]
pub fn pick_folder() -> Option<PathBuf> {
    win::pick_folder()
}

#[cfg(windows)]
pub fn notify_received(title: &str, body: &str, open_path: Option<&Path>) {
    win::notify_received(title, body, open_path);
}

#[cfg(not(windows))]
pub fn pick_folder() -> Option<PathBuf> {
    None
}

#[cfg(not(windows))]
pub fn notify_received(_title: &str, _body: &str, _open_path: Option<&Path>) {}
