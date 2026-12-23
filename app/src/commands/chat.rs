//! Text messaging and channel commands.

use finch_client_core::api::{ApiClient, UserDto};
use std::sync::atomic::Ordering;
pub use finch_client_core::api::{ChannelInfoDto, MessagesHistoryDto};
use finch_protocol::messages::ClientMessage;
use finch_protocol::models::{AttachmentInfo, MemberActivitySummary, UserStatus, WinterTreeState};
use tauri::State;
use tracing::info;
use uuid::Uuid;

use crate::state::AppState;

async fn api_client(state: &AppState) -> Result<ApiClient, String> {
    state
        .api
        .read()
        .await
        .clone()
        .ok_or_else(|| "Not authenticated".to_string())
}

#[tauri::command]
pub async fn list_channels(state: State<'_, AppState>) -> Result<Vec<ChannelInfoDto>, String> {
    let channels = api_client(&state)
        .await?
        .list_channels()
        .await
        .map_err(|e| format!("Failed to fetch channels: {}", e))?;
    remember_channel_bitrates(&state, &channels).await;
    Ok(channels)
}

/// Keeps each voice channel's bitrate so joining a room can use it without another request.
pub(crate) async fn remember_channel_bitrates(state: &AppState, channels: &[ChannelInfoDto]) {
    let mut cache = state.channel_bitrates.write().await;
    for channel in channels {
        cache.insert(channel.short_id, channel.bitrate_kbps);
    }
}

#[tauri::command]
pub async fn create_channel(
    name: String,
    channel_type: String,
    topic: Option<String>,
    bitrate_kbps: Option<u32>,
    state: State<'_, AppState>,
) -> Result<ChannelInfoDto, String> {
    api_client(&state)
        .await?
        .create_channel(&name, &channel_type, topic, bitrate_kbps)
        .await
        .map_err(|e| format!("Failed to create channel: {}", e))
}

#[tauri::command]
pub async fn fetch_channel_messages(
    channel_id: String,
    before: Option<i64>,
    before_id: Option<String>,
    attachments_only: Option<bool>,
    limit: Option<u32>,
    state: State<'_, AppState>,
) -> Result<MessagesHistoryDto, String> {
    let ch_uuid = Uuid::parse_str(&channel_id)
        .map_err(|e| format!("Invalid channel UUID: {}", e))?;
    let api = api_client(&state).await?;
    let result = if before_id.is_some() || attachments_only == Some(true) {
        let cursor = before_id.as_deref().map(parse_id).transpose()?;
        api.fetch_history_page(ch_uuid, cursor, limit.unwrap_or(50), attachments_only.unwrap_or(false)).await
    } else {
        api.fetch_messages(ch_uuid, before, limit.unwrap_or(50)).await
    };
    result.map_err(|e| format!("Failed to fetch messages: {}", e))
}

#[tauri::command]
pub async fn send_text_message(
    channel_id: String,
    content: String,
    attachments: Option<Vec<String>>,
    client_msg_id: Option<String>,
    reply_to: Option<String>,
    state: State<'_, AppState>,
) -> Result<(), String> {
    let ch_uuid = Uuid::parse_str(&channel_id)
        .map_err(|e| format!("Invalid channel UUID: {}", e))?;
    let client_msg_id = client_msg_id
        .map(|id| Uuid::parse_str(&id).map_err(|e| format!("Invalid message id: {}", e)))
        .transpose()?;

    let reply_to = reply_to.map(|id| parse_id(&id)).transpose()?;

    let attach_uuids: Vec<Uuid> = attachments
        .unwrap_or_default()
        .into_iter()
        .filter_map(|s| Uuid::parse_str(&s).ok())
        .collect();

    let tx_opt = state.control_tx.read().await.clone();
    let tx = tx_opt.ok_or_else(|| "Not connected via QUIC Control Stream".to_string())?;

    tx.send(ClientMessage::SendMessage {
        channel_id: ch_uuid,
        content,
        attachments: attach_uuids,
        client_msg_id,
        reply_to,
    })
    .await
    .map_err(|e| format!("Failed to queue message: {}", e))?;

    info!("Message sent to channel {}", channel_id);
    Ok(())
}

#[tauri::command]
pub async fn upload_file(
    filename: String,
    content_type: String,
    data: Vec<u8>,
    state: State<'_, AppState>,
) -> Result<AttachmentInfo, String> {
    api_client(&state)
        .await?
        .upload_file(&filename, data, &content_type)
        .await
        .map_err(|e| format!("File upload failed: {}", e))
}

/// Starts recording a voice message from the microphone (nothing is sent to a room).
#[tauri::command]
pub async fn voice_note_start(app: tauri::AppHandle, state: State<'_, AppState>) -> Result<(), String> {
    crate::voice_note::start(&state, app).await
}

/// Ends the recording: the Ogg/Opus bytes, the length and the waveform.
#[tauri::command]
pub async fn voice_note_stop(state: State<'_, AppState>) -> Result<crate::voice_note::VoiceNote, String> {
    crate::voice_note::stop(&state).await
}

#[tauri::command]
pub async fn voice_note_cancel(state: State<'_, AppState>) -> Result<(), String> {
    crate::voice_note::cancel(&state).await
}

/// Uploads a finished voice message as an ordinary attachment, with its length and waveform.
#[tauri::command]
pub async fn upload_voice_note(
    data: Vec<u8>,
    duration_ms: u64,
    waveform: Vec<u8>,
    state: State<'_, AppState>,
) -> Result<AttachmentInfo, String> {
    if waveform.len() != crate::voice_note::WAVEFORM_BARS {
        return Err("The waveform of a voice message has 64 values".to_string());
    }
    api_client(&state)
        .await?
        .upload_voice_note(data, duration_ms, &waveform)
        .await
        .map_err(|e| format!("File upload failed: {}", e))
}

#[tauri::command]
pub async fn mark_channel_read(channel_id: String, message_id: String, state: State<'_, AppState>) -> Result<(), String> {
    api_client(&state).await?.mark_read(parse_id(&channel_id)?, parse_id(&message_id)?).await.map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn download_thumb(id: String, state: State<'_, AppState>) -> Result<tauri::ipc::Response, String> {
    let bytes = api_client(&state)
        .await?
        .download_thumb(parse_id(&id)?)
        .await
        .map_err(|e| format!("Preview failed: {}", e))?;
    Ok(tauri::ipc::Response::new(bytes.to_vec()))
}

#[tauri::command]
pub async fn download_file(id: String, state: State<'_, AppState>) -> Result<tauri::ipc::Response, String> {
    let id = parse_id(&id)?;
    let bytes = api_client(&state).await?.download_file(id).await.map_err(|e| format!("Download failed: {e}"))?;
    Ok(tauri::ipc::Response::new(bytes.to_vec()))
}

#[tauri::command]
pub async fn download_file_with_progress(
    id: String,
    on_progress: tauri::ipc::Channel<(usize, Option<u64>)>,
    state: State<'_, AppState>,
) -> Result<tauri::ipc::Response, String> {
    let id = parse_id(&id)?;
    let bytes = api_client(&state).await?
        .download_file_with_progress(id, |received, total| {
            let _ = on_progress.send((received, total));
        })
        .await
        .map_err(|e| format!("Download failed: {e}"))?;
    Ok(tauri::ipc::Response::new(bytes.to_vec()))
}

fn parse_id(id: &str) -> Result<Uuid, String> {
    Uuid::parse_str(id).map_err(|e| format!("Invalid id: {}", e))
}

#[tauri::command]
pub async fn winter_tree(state: State<'_, AppState>) -> Result<WinterTreeState, String> {
    api_client(&state).await?.winter_tree().await.map_err(|error| error.to_string())
}

#[tauri::command]
pub async fn decorate_tree(style: String, state: State<'_, AppState>) -> Result<WinterTreeState, String> {
    api_client(&state).await?.decorate_tree(&style).await.map_err(|error| error.to_string())
}

async fn direct_api(state: &AppState, owner: &str, generation: u64) -> Result<ApiClient, String> {
    let (session, api) = ProfileOwner::capture(state).await?;
    if session.generation != generation || session.id != owner {
        return Err("Session changed".into());
    }
    Ok(api)
}

#[tauri::command]
pub async fn double_config(state: State<'_, AppState>, owner: String, generation: u64, request: serde_json::Value)
    -> Result<serde_json::Value, String>
{
    direct_api(&state, &owner, generation).await?.double_config(&request).await.map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn direct_inbox(state: State<'_, AppState>, owner: String, generation: u64)
    -> Result<Vec<finch_protocol::models::DirectThread>, String>
{
    direct_api(&state, &owner, generation).await?.direct_inbox().await.map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn direct_history(state: State<'_, AppState>, owner: String, generation: u64, peer: Uuid, before: Option<i64>)
    -> Result<Vec<finch_protocol::models::DirectMessage>, String>
{
    direct_api(&state, &owner, generation).await?.direct_history(peer, before).await.map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn direct_send(state: State<'_, AppState>, owner: String, generation: u64, peer: Uuid, body: String, nonce: Uuid)
    -> Result<finch_protocol::models::DirectMessage, String>
{
    direct_api(&state, &owner, generation).await?.direct_send(peer, &body, nonce).await.map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn direct_read(state: State<'_, AppState>, owner: String, generation: u64, peer: Uuid, id: i64) -> Result<(), String> {
    direct_api(&state, &owner, generation).await?.direct_read(peer, id).await.map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn member_activity(period: String, state: State<'_, AppState>) -> Result<Vec<MemberActivitySummary>, String> {
    api_client(&state).await?.member_activity(&period).await.map_err(|error| error.to_string())
}

#[tauri::command]
pub async fn edit_message(message_id: String, content: String, state: State<'_, AppState>) -> Result<(), String> {
    api_client(&state).await?.edit_message(parse_id(&message_id)?, &content).await.map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn delete_message(message_id: String, state: State<'_, AppState>) -> Result<(), String> {
    api_client(&state).await?.delete_message(parse_id(&message_id)?).await.map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn set_reaction(message_id: String, emoji: String, on: bool, state: State<'_, AppState>) -> Result<(), String> {
    let api = api_client(&state).await?;
    let id = parse_id(&message_id)?;
    let result = if on { api.add_reaction(id, &emoji).await } else { api.remove_reaction(id, &emoji).await };
    result.map_err(|e| e.to_string())
}

/// Tell the others we are typing in a channel (the server throttles it).
#[tauri::command]
pub async fn send_typing(channel_id: String, state: State<'_, AppState>) -> Result<(), String> {
    let channel_id = parse_id(&channel_id)?;
    let tx = state.control_tx.read().await.clone().ok_or_else(|| "Not connected".to_string())?;
    tx.send(ClientMessage::Typing { channel_id }).await.map_err(|e| e.to_string())
}

struct ProfileOwner {
    id: String,
    generation: u64,
}

impl ProfileOwner {
    async fn capture(state: &AppState) -> Result<(Self, ApiClient), String> {
        let generation = state.session_generation.load(Ordering::SeqCst);
        let id = state.current_user.read().await.as_ref()
            .map(|me| me.id.clone()).ok_or("Not authenticated")?;
        let api = api_client(state).await?;
        if generation != state.session_generation.load(Ordering::SeqCst) {
            return Err("Session changed".into());
        }
        Ok((Self { id, generation }, api))
    }

    async fn apply(&self, state: &AppState, update: impl FnOnce(&mut UserDto)) {
        if let Some(me) = state.current_user.write().await.as_mut()
            && me.id == self.id && state.session_generation.load(Ordering::SeqCst) == self.generation {
            update(me);
        }
    }
}

#[cfg(test)]
#[tokio::test]
async fn stale_profile_writes_cannot_cross_accounts_or_logins() {
    let state = AppState::new();
    *state.current_user.write().await = Some(UserDto {
        id: "bob".into(), username: "bob".into(), display_name: "Bob".into(),
        role: "member".into(), avatar_url: None,
    });
    state.session_generation.store(2, Ordering::SeqCst);
    for (id, generation) in [("alice", 2), ("bob", 1)] {
        let owner = ProfileOwner { id: id.into(), generation };
        owner.apply(&state, |user| user.display_name = "stale".into()).await;
        assert_eq!(state.current_user.read().await.as_ref().unwrap().display_name, "Bob");
    }
    let current = ProfileOwner { id: "bob".into(), generation: 2 };
    current.apply(&state, |user| user.display_name = "new".into()).await;
    assert_eq!(state.current_user.read().await.as_ref().unwrap().display_name, "new");
}

#[tauri::command]
pub async fn update_profile(display_name: String, state: State<'_, AppState>) -> Result<UserDto, String> {
    let (owner, api) = ProfileOwner::capture(&state).await?;
    let user = api.update_profile(&display_name).await.map_err(|e| e.to_string())?;
    if user.id != owner.id { return Err("Session changed".into()); }
    owner.apply(&state, |me| me.display_name.clone_from(&user.display_name)).await;
    Ok(user)
}

#[tauri::command]
pub async fn change_password(current_password: String, new_password: String, state: State<'_, AppState>) -> Result<(), String> {
    api_client(&state)
        .await?
        .change_password(&current_password, &new_password)
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn upload_avatar(data: Vec<u8>, content_type: String, state: State<'_, AppState>) -> Result<finch_client_core::api::UserDto, String> {
    let (owner, api) = ProfileOwner::capture(&state).await?;
    let user = api.upload_avatar(data, &content_type).await.map_err(|e| e.to_string())?;
    if user.id != owner.id { return Err("Session changed".into()); }
    // Keep the signed-in user the app remembers in step with the server.
    owner.apply(&state, |me| me.avatar_url.clone_from(&user.avatar_url)).await;
    Ok(user)
}

#[tauri::command]
pub async fn remove_avatar(state: State<'_, AppState>) -> Result<(), String> {
    let (owner, api) = ProfileOwner::capture(&state).await?;
    api.delete_avatar().await.map_err(|e| e.to_string())?;
    owner.apply(&state, |me| me.avatar_url = None).await;
    Ok(())
}

#[tauri::command]
pub async fn download_avatar(user_id: String, state: State<'_, AppState>) -> Result<tauri::ipc::Response, String> {
    let bytes = api_client(&state).await?.download_avatar(parse_id(&user_id)?).await.map_err(|e| e.to_string())?;
    Ok(tauri::ipc::Response::new(bytes.to_vec()))
}

#[tauri::command]
pub async fn upload_join_sound(data: Vec<u8>, state: State<'_, AppState>) -> Result<(), String> {
    api_client(&state).await?.upload_join_sound(data).await.map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn remove_join_sound(state: State<'_, AppState>) -> Result<(), String> {
    api_client(&state).await?.delete_join_sound().await.map_err(|e| e.to_string())
}

/// A user's join sound (WAV bytes); an empty response means they have none.
#[tauri::command]
pub async fn download_join_sound(user_id: String, state: State<'_, AppState>) -> Result<tauri::ipc::Response, String> {
    match api_client(&state).await?.download_join_sound_cached(parse_id(&user_id)?, None).await {
        Ok((bytes, _)) => Ok(tauri::ipc::Response::new(bytes.map(|b| b.to_vec()).unwrap_or_default())),
        Err(finch_client_core::error::ClientError::Http { status: 404, .. }) => Ok(tauri::ipc::Response::new(Vec::<u8>::new())),
        Err(e) => Err(e.to_string()),
    }
}

/// Choose how you appear: `online`, `idle` or `donotdisturb`, with an optional short text.
#[tauri::command]
pub async fn set_status(status: String, text: Option<String>, state: State<'_, AppState>) -> Result<(), String> {
    let status = match status.as_str() {
        "online" => UserStatus::Online,
        "idle" => UserStatus::Idle,
        "donotdisturb" => UserStatus::DoNotDisturb,
        other => return Err(format!("Unknown status \"{other}\"")),
    };
    let tx = state.control_tx.read().await.clone().ok_or_else(|| "Not connected via QUIC Control Stream".to_string())?;
    if status == UserStatus::DoNotDisturb
        && let Some(user) = state.current_user.read().await.as_ref()
        && let Ok(user_id) = user.id.parse()
    {
        state.game_activity.lock().await.set_status(user_id, status).await;
    }
    tx.send(ClientMessage::SetStatus { status, text }).await.map_err(|e| format!("Failed to queue status: {e}"))
}

#[tauri::command]
pub async fn search_messages(
    text: String,
    channel_id: Option<String>,
    limit: Option<u32>,
    offset: Option<u32>,
    state: State<'_, AppState>,
) -> Result<Vec<finch_client_core::api::SearchHitDto>, String> {
    let channel = channel_id.map(|id| parse_id(&id)).transpose()?;
    api_client(&state).await?.search_messages(&text, channel, limit.unwrap_or(30), offset.unwrap_or(0)).await.map_err(|e| e.to_string())
}
