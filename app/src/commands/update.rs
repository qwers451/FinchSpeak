//! Separate discovery and preparation from the user's decision to restart.
use std::{path::PathBuf, sync::atomic::Ordering};
use tauri::{AppHandle, Manager, State, ipc::Channel};

use crate::state::AppState;
use crate::updater::{self, UpdateInfo};

#[tauri::command]
pub fn app_version() -> &'static str {
    env!("CARGO_PKG_VERSION")
}

#[derive(serde::Serialize)]
pub struct ClientUpdate {
    #[serde(flatten)]
    info: UpdateInfo,
    installed: bool,
}

#[derive(serde::Serialize, Clone)]
pub struct Progress {
    downloaded: usize,
    total: Option<u64>,
}

// Avoid concurrent checks replacing the offer while setup is being staged.
static OPERATION: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

fn client() -> Result<reqwest::Client, String> {
    reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(120))
        .connect_timeout(std::time::Duration::from_secs(15))
        .user_agent(concat!("FinchSpeak/", env!("CARGO_PKG_VERSION")))
        .build()
        .map_err(|e| e.to_string())
}

async fn bounded_body(mut response: reqwest::Response, limit: usize, progress: Option<&Channel<Progress>>) -> Result<Vec<u8>, String> {
    let total = response.content_length();
    if total.is_some_and(|size| size > limit as u64) {
        return Err("Update download exceeds size limit".into());
    }
    let mut data = Vec::new();
    let mut last = 0;
    while let Some(chunk) = response.chunk().await.map_err(|e| e.to_string())? {
        if chunk.len() > limit - data.len() {
            return Err("Update download exceeds size limit".into());
        }
        data.extend_from_slice(&chunk);
        if let Some(channel) = progress
            && (last == 0 || data.len() - last >= 128 * 1024 || Some(data.len() as u64) == total)
        {
            last = data.len();
            let _ = channel.send(Progress { downloaded: last, total });
        }
    }
    Ok(data)
}

#[tauri::command]
pub async fn check_update(state: State<'_, AppState>) -> Result<Option<ClientUpdate>, String> {
    let _operation = OPERATION.lock().await;
    let response = client()?.get(updater::MANIFEST_URL).send().await.map_err(|e| format!("Could not reach the update server: {e}"))?;
    if response.status() == reqwest::StatusCode::NOT_FOUND {
        *state.pending_update.lock().await = None;
        return Ok(None);
    }
    if !response.status().is_success() {
        return Err(format!("The update server answered {}", response.status()));
    }
    let bytes = bounded_body(response, updater::MAX_MANIFEST_BYTES, None).await?;
    let manifest: updater::Manifest = serde_json::from_slice(&bytes).map_err(|_| "The update information is not readable".to_string())?;
    let offered = updater::offer(env!("CARGO_PKG_VERSION"), &manifest);
    let info = offered.as_ref().map(|(info, _)| ClientUpdate { info: info.clone(), installed: updater::installed_copy() });
    *state.pending_update.lock().await = offered;
    Ok(info)
}

async fn selected(state: &AppState, version: &str) -> Result<updater::PlatformEntry, String> {
    state.pending_update.lock().await.as_ref()
        .filter(|(info, _)| info.version == version)
        .map(|(_, entry)| entry.clone())
        .ok_or_else(|| "Check for updates again".to_string())
}

fn cached_setup(app: &AppHandle) -> Result<PathBuf, String> {
    // No part of the path comes from the network. Keep at most one release.
    Ok(app.path().app_cache_dir().map_err(|e| e.to_string())?.join("updates").join("FinchSpeak-setup.exe"))
}

#[tauri::command]
pub async fn prepare_update(state: State<'_, AppState>, app: AppHandle, version: String, progress: Channel<Progress>) -> Result<(), String> {
    let _operation = OPERATION.lock().await;
    let entry = selected(&state, &version).await?;
    if !updater::download_allowed(&entry.url) {
        return Err("The update points somewhere that is not allowed".into());
    }
    let path = cached_setup(&app)?;
    if updater::checked_file(&path, &entry.signature, updater::PUBLIC_KEY_BASE64).is_ok() {
        return Ok(());
    }
    let response = client()?.get(&entry.url).send().await.map_err(|e| format!("Download failed: {e}"))?;
    if !response.status().is_success() {
        return Err(format!("Download failed: {}", response.status()));
    }
    let bytes = bounded_body(response, updater::MAX_INSTALLER_BYTES, Some(&progress)).await?;
    updater::verify(&bytes, &entry.signature, updater::PUBLIC_KEY_BASE64)?;

    let folder = path.parent().ok_or("Invalid update folder")?;
    tokio::fs::create_dir_all(folder).await.map_err(|e| e.to_string())?;
    let partial = folder.join(format!("{}.part", uuid::Uuid::new_v4()));
    let saved = async {
        use tokio::io::AsyncWriteExt;
        let mut file = tokio::fs::File::create_new(&partial).await?;
        file.write_all(&bytes).await?;
        file.flush().await?;
        drop(file);
        tokio::fs::rename(&partial, &path).await
    }.await;
    if let Err(e) = saved {
        let _ = tokio::fs::remove_file(&partial).await;
        return Err(format!("Could not save the installer: {e}"));
    }
    Ok(())
}

#[tauri::command]
pub async fn install_update(state: State<'_, AppState>, app: AppHandle, version: String, installed: bool) -> Result<(), String> {
    let _operation = OPERATION.try_lock().map_err(|_| "Update in progress")?;
    let entry = selected(&state, &version).await?;
    let path = cached_setup(&app)?;
    let guard = updater::checked_file(&path, &entry.signature, updater::PUBLIC_KEY_BASE64)?;
    if updater::installed_copy() != installed {
        return Err("Installation changed. Check for updates again.".into());
    }
    let _transition = state.voice_transition.try_lock().map_err(|_| "Voice session is busy")?;
    if state.current_voice_channel.read().await.is_some()
        || state.screen_sharer.lock().map_err(|_| "Screen session is busy")?.is_some()
    {
        return Err("Leave voice and stop screen sharing before restarting".into());
    }
    if state.quitting.load(Ordering::SeqCst) {
        return Err("Already quitting".into());
    }
    updater::queue_installer(&path, installed, guard)?;
    state.quitting.store(true, Ordering::SeqCst);
    app.exit(0);
    Ok(())
}
