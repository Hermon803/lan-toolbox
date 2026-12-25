use crate::state::AppState;
use std::sync::Arc;

#[cfg(windows)]
mod win {
    use super::*;
    use crate::core::normalize_clipboard_text;
    use serde_json::json;
    use std::sync::OnceLock;
    use std::sync::atomic::{AtomicU32, Ordering};
    use windows::Win32::Foundation::{HANDLE, HGLOBAL, HINSTANCE, HWND, LPARAM, LRESULT, WPARAM};
    use windows::Win32::System::DataExchange::{
        AddClipboardFormatListener, CloseClipboard, EmptyClipboard, GetClipboardData,
        GetClipboardSequenceNumber, OpenClipboard, RemoveClipboardFormatListener, SetClipboardData,
    };
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::System::Memory::{
        GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock,
    };
    use windows::Win32::System::Threading::GetCurrentThreadId;
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetMessageW,
        HWND_MESSAGE, MSG, PostThreadMessageW, RegisterClassW, TranslateMessage, WINDOW_EX_STYLE,
        WINDOW_STYLE, WM_CLIPBOARDUPDATE, WM_QUIT, WNDCLASSW,
    };
    use windows::core::PCWSTR;

    const CF_UNICODETEXT: u32 = 13;

    static GLOBAL_STATE: OnceLock<Arc<AppState>> = OnceLock::new();
    static LISTENER_TID: AtomicU32 = AtomicU32::new(0);

    pub fn read_system_clipboard() -> Option<String> {
        unsafe {
            let mut opened = false;
            for _ in 0..5 {
                if OpenClipboard(None).is_ok() {
                    opened = true;
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            if !opened {
                return None;
            }
            let result = (|| -> Option<String> {
                let handle: HANDLE = GetClipboardData(CF_UNICODETEXT).ok()?;
                let hmem = HGLOBAL(handle.0);
                let ptr = GlobalLock(hmem) as *const u16;
                if ptr.is_null() {
                    return None;
                }
                let max_bytes = GlobalSize(hmem);
                let max_u16 = max_bytes / 2;
                let slice = std::slice::from_raw_parts(ptr, max_u16);
                let end = slice.iter().position(|&c| c == 0).unwrap_or(slice.len());
                let text = String::from_utf16_lossy(&slice[..end]);
                let _ = GlobalUnlock(hmem);
                Some(text)
            })();
            let _ = CloseClipboard();
            result
        }
    }

    pub fn write_system_clipboard(text: &str) {
        let win_text = text.replace("\r\n", "\n").replace('\n', "\r\n");
        let mut utf16: Vec<u16> = win_text.encode_utf16().collect();
        utf16.push(0);
        let byte_len = utf16.len() * 2;

        unsafe {
            let mut opened = false;
            for _ in 0..5 {
                if OpenClipboard(None).is_ok() {
                    opened = true;
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            if !opened {
                return;
            }
            let _ = EmptyClipboard();
            if let Ok(hmem) = GlobalAlloc(GMEM_MOVEABLE, byte_len) {
                let dst = GlobalLock(hmem) as *mut u16;
                if !dst.is_null() {
                    std::ptr::copy_nonoverlapping(utf16.as_ptr(), dst, utf16.len());
                    let _ = GlobalUnlock(hmem);
                    // 成功后系统接管 hmem 所有权，不要再释放
                    let _ = SetClipboardData(CF_UNICODETEXT, Some(HANDLE(hmem.0)));
                }
            }
            let _ = CloseClipboard();
        }
    }

    unsafe extern "system" fn wnd_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        if msg == WM_CLIPBOARDUPDATE
            && let Some(state) = GLOBAL_STATE.get()
            && let Some(raw) = read_system_clipboard()
        {
            let norm = normalize_clipboard_text(&raw);
            let is_same = state
                .last_clip
                .lock()
                .map(|last| *last == norm)
                .unwrap_or(false);
            if !norm.is_empty()
                && !is_same
                && let Some(item) = state.add_clipboard_item(&norm, "pc", false)
            {
                state.broadcast(&json!({
                    "type": "clipboard",
                    "item": item,
                }));
            }
        }
        unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
    }

    pub fn spawn_clipboard_watcher(state: Arc<AppState>) {
        // 初始化基准值，避免启动时把历史剪贴板当作新内容推送
        if let Some(cur) = read_system_clipboard()
            && let Ok(mut last) = state.last_clip.lock()
        {
            *last = normalize_clipboard_text(&cur);
        }
        let _ = GLOBAL_STATE.set(Arc::clone(&state));

        std::thread::Builder::new()
            .name("win32-clipboard".to_string())
            .spawn(move || unsafe {
                LISTENER_TID.store(GetCurrentThreadId(), Ordering::SeqCst);
                let _ = GetClipboardSequenceNumber();

                let hinstance = GetModuleHandleW(None).ok().map(|m| HINSTANCE(m.0));
                let class_name: Vec<u16> = "LanToolboxClipListener\0".encode_utf16().collect();
                let wc = WNDCLASSW {
                    lpfnWndProc: Some(wnd_proc),
                    hInstance: hinstance.unwrap_or_default(),
                    lpszClassName: PCWSTR(class_name.as_ptr()),
                    ..Default::default()
                };
                let _ = RegisterClassW(&wc);

                let Ok(hwnd) = CreateWindowExW(
                    WINDOW_EX_STYLE(0),
                    PCWSTR(class_name.as_ptr()),
                    PCWSTR(class_name.as_ptr()),
                    WINDOW_STYLE(0),
                    0,
                    0,
                    0,
                    0,
                    Some(HWND_MESSAGE),
                    None,
                    hinstance,
                    None,
                ) else {
                    return;
                };

                let _ = AddClipboardFormatListener(hwnd);

                let mut msg = MSG::default();
                while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
                    if state.is_stopping() {
                        break;
                    }
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }

                let _ = RemoveClipboardFormatListener(hwnd);
                let _ = DestroyWindow(hwnd);
            })
            .ok();
    }

    pub fn stop_clipboard_watcher() {
        let tid = LISTENER_TID.load(Ordering::SeqCst);
        if tid != 0 {
            unsafe {
                let _ = PostThreadMessageW(tid, WM_QUIT, WPARAM(0), LPARAM(0));
            }
        }
    }
}

#[cfg(windows)]
pub fn write_system_clipboard(text: &str) {
    win::write_system_clipboard(text);
}

#[cfg(windows)]
pub fn spawn_clipboard_watcher(state: Arc<AppState>) {
    win::spawn_clipboard_watcher(state);
}

#[cfg(windows)]
pub fn stop_clipboard_watcher() {
    win::stop_clipboard_watcher();
}

#[cfg(not(windows))]
pub fn write_system_clipboard(_text: &str) {}

#[cfg(not(windows))]
pub fn spawn_clipboard_watcher(_state: Arc<AppState>) {}

#[cfg(not(windows))]
pub fn stop_clipboard_watcher() {}
