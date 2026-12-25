use crate::core::{APP_VERSION, GITHUB_REPO, parse_version};
use crate::state::AppState;
use futures_util::StreamExt;
use serde::Serialize;
use serde_json::Value;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::AsyncWriteExt;

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateCheckInfo {
    pub ok: bool,
    pub current_version: String,
    pub latest_version: String,
    pub tag_name: String,
    pub has_update: bool,
    pub download_url: String,
    pub html_url: String,
    pub release_notes: String,
    pub is_frozen: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

pub async fn check_github_release() -> UpdateCheckInfo {
    let html_fallback = format!("https://github.com/{GITHUB_REPO}/releases");
    let api_url = format!("https://api.github.com/repos/{GITHUB_REPO}/releases/latest");
    let client = match reqwest::Client::builder()
        .timeout(Duration::from_secs(10))
        .user_agent(format!("LanToolbox/{APP_VERSION}"))
        .build()
    {
        Ok(c) => c,
        Err(e) => {
            return UpdateCheckInfo {
                ok: false,
                current_version: APP_VERSION.to_string(),
                latest_version: APP_VERSION.to_string(),
                tag_name: String::new(),
                has_update: false,
                download_url: String::new(),
                html_url: html_fallback,
                release_notes: String::new(),
                is_frozen: is_release_binary(),
                error: Some(format!("初始化更新客户端失败: {e}")),
            };
        }
    };

    let resp = client
        .get(&api_url)
        .header("Accept", "application/vnd.github+json")
        .send()
        .await;

    let data: Value = match resp {
        Ok(r) => match r.error_for_status() {
            Ok(ok_r) => match ok_r.json().await {
                Ok(v) => v,
                Err(e) => return fail_info(html_fallback, format!("解析更新信息失败: {e}")),
            },
            Err(e) => return fail_info(html_fallback, format!("检查更新失败: {e}")),
        },
        Err(e) => return fail_info(html_fallback, format!("检查更新失败: {e}")),
    };

    let tag = data
        .get("tag_name")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let latest = tag.trim_start_matches(['v', 'V']);
    let latest_version = if latest.is_empty() {
        APP_VERSION.to_string()
    } else {
        latest.to_string()
    };

    let mut exe_url = String::new();
    if let Some(assets) = data.get("assets").and_then(|v| v.as_array()) {
        for a in assets {
            let name = a
                .get("name")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_ascii_lowercase();
            if name.ends_with(".exe") {
                exe_url = a
                    .get("browser_download_url")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
                break;
            }
        }
    }

    let html_url = data
        .get("html_url")
        .and_then(|v| v.as_str())
        .unwrap_or(&html_fallback)
        .to_string();
    let notes: String = data
        .get("body")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .chars()
        .take(1500)
        .collect();

    UpdateCheckInfo {
        ok: true,
        current_version: APP_VERSION.to_string(),
        has_update: parse_version(&latest_version) > parse_version(APP_VERSION),
        latest_version,
        tag_name: tag,
        download_url: exe_url,
        html_url,
        release_notes: notes,
        is_frozen: is_release_binary(),
        error: None,
    }
}

fn fail_info(html_url: String, error: String) -> UpdateCheckInfo {
    UpdateCheckInfo {
        ok: false,
        current_version: APP_VERSION.to_string(),
        latest_version: APP_VERSION.to_string(),
        tag_name: String::new(),
        has_update: false,
        download_url: String::new(),
        html_url,
        release_notes: String::new(),
        is_frozen: is_release_binary(),
        error: Some(error),
    }
}

pub fn is_release_binary() -> bool {
    cfg!(all(windows, not(debug_assertions)))
}

#[cfg(windows)]
pub async fn download_and_schedule_replace(download_url: String, state: Arc<AppState>) {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;

    let Ok(current_exe) = std::env::current_exe() else {
        return;
    };
    let Some(parent) = current_exe.parent() else {
        return;
    };
    let new_exe = current_exe.with_extension("exe.new");
    let updater_bat = parent.join("_lan_toolbox_update.bat");

    let Ok(client) = reqwest::Client::builder()
        .timeout(Duration::from_secs(120))
        .user_agent(format!("LanToolbox/{APP_VERSION}"))
        .build()
    else {
        return;
    };

    let Ok(resp) = client.get(&download_url).send().await else {
        return;
    };
    if !resp.status().is_success() {
        return;
    }

    let Ok(mut out) = tokio::fs::File::create(&new_exe).await else {
        return;
    };
    let mut stream = resp.bytes_stream();
    while let Some(chunk_res) = stream.next().await {
        let Ok(chunk) = chunk_res else {
            drop(out);
            let _ = tokio::fs::remove_file(&new_exe).await;
            return;
        };
        if out.write_all(&chunk).await.is_err() {
            drop(out);
            let _ = tokio::fs::remove_file(&new_exe).await;
            return;
        }
    }
    if out.flush().await.is_err() {
        return;
    }
    drop(out);

    let pid = std::process::id();
    let bat_content = format!(
        "@echo off\r\n\
chcp 65001 >nul\r\n\
set PID={pid}\r\n\
:waitloop\r\n\
tasklist /FI \"PID eq %PID%\" 2>nul | find \"%PID%\" >nul\r\n\
if not errorlevel 1 (\r\n\
  timeout /t 1 /nobreak >nul\r\n\
  goto waitloop\r\n\
)\r\n\
move /Y \"{new}\" \"{cur}\" >nul\r\n\
start \"\" \"{cur}\"\r\n\
del \"%~f0\"\r\n",
        new = new_exe.display(),
        cur = current_exe.display()
    );
    if tokio::fs::write(&updater_bat, bat_content.as_bytes())
        .await
        .is_err()
    {
        return;
    }

    let _ = std::process::Command::new("cmd.exe")
        .args(["/c", &updater_bat.to_string_lossy()])
        .creation_flags(CREATE_NO_WINDOW)
        .spawn();

    tokio::time::sleep(Duration::from_millis(300)).await;
    state.request_stop();
    std::process::exit(0);
}

#[cfg(not(windows))]
pub async fn download_and_schedule_replace(_download_url: String, _state: Arc<AppState>) {}
