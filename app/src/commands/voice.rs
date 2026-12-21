//! Voice room management, audio devices, and volume controls.

use std::sync::atomic::Ordering;

use finch_audio::{list_input_devices, list_output_devices};
use finch_protocol::activities::ActivityCommand;
use finch_protocol::messages::ClientMessage;
use tauri::{AppHandle, Emitter, State};
use tracing::info;
use uuid::Uuid;

use crate::state::{AppState, AudioDeviceSelection, VoiceSettingsDto};

/// Ends our screen share for a room switch. Returns the generation that was ended, or `None`
/// when we were not sharing (then nothing is sent).
async fn end_share_for_room_change(
    state: &AppState,
    tx: &tokio::sync::mpsc::Sender<ClientMessage>,
) -> Option<u64> {
    let generation = state.screen_share_generation().ok()?;
    if !state.stop_screen_share() {
        return None;
    }
    let _ = tx.send(ClientMessage::StopScreenShare).await;
    Some(generation)
}

#[derive(serde::Serialize)]
pub struct AudioDeviceDto {
    pub name: String,
    pub is_default: bool,
}

#[derive(serde::Serialize)]
pub struct AudioDevicesDto {
    pub inputs: Vec<AudioDeviceDto>,
    pub outputs: Vec<AudioDeviceDto>,
    /// What the user picked; `null` = system default.
    pub selected_input: Option<String>,
    pub selected_output: Option<String>,
}

/// Sends a flock call from my current room (the frontend joins the target room itself).
async fn send_call(state: &AppState, message: ClientMessage) -> Result<(), String> {
    if state.current_voice_channel.read().await.is_none() {
        return Err("Not in a voice channel".into());
    }
    let sender = state.control_tx.read().await.clone().ok_or("Not connected via QUIC")?;
    sender.send(message).await.map_err(|e| e.to_string())
}

/// "Позвать за собой": everybody in my room is called to `target_channel`.
#[tauri::command]
pub async fn call_flock(target_channel: String, state: State<'_, AppState>) -> Result<(), String> {
    let target_channel = Uuid::parse_str(&target_channel).map_err(|e| format!("Invalid channel UUID: {}", e))?;
    send_call(&state, ClientMessage::CallFlock { target_channel }).await
}

/// "Позвать сюда": one person is called to my room.
#[tauri::command]
pub async fn call_user(user_id: String, state: State<'_, AppState>) -> Result<(), String> {
    let user_id = Uuid::parse_str(&user_id).map_err(|e| format!("Invalid user UUID: {}", e))?;
    send_call(&state, ClientMessage::CallUser { user_id }).await
}

fn parse_ring(ring_id: &str) -> Result<Uuid, String> {
    Uuid::parse_str(ring_id).map_err(|e| format!("Invalid call UUID: {}", e))
}

/// Ring one person until they answer; they hear `ringtone`.
#[tauri::command]
pub async fn ring_user(user_id: String, ringtone: String, state: State<'_, AppState>) -> Result<(), String> {
    let user_id = Uuid::parse_str(&user_id).map_err(|e| format!("Invalid user UUID: {}", e))?;
    send_call(&state, ClientMessage::RingUser { user_id, ringtone }).await
}

/// Hang up a call I started.
#[tauri::command]
pub async fn cancel_ring(ring_id: String, state: State<'_, AppState>) -> Result<(), String> {
    send_call(&state, ClientMessage::CancelRing { ring_id: parse_ring(&ring_id)? }).await
}

/// Answer or decline a call to me; I may be in no room at all.
#[tauri::command]
pub async fn answer_ring(ring_id: String, accept: bool, state: State<'_, AppState>) -> Result<(), String> {
    let ring_id = parse_ring(&ring_id)?;
    let sender = state.control_tx.read().await.clone().ok_or("Not connected via QUIC")?;
    sender.send(ClientMessage::AnswerRing { ring_id, accept }).await.map_err(|e| e.to_string())
}

/// Start, play or close the activity of my voice room.
#[tauri::command]
pub async fn room_activity_command(command: ActivityCommand, state: State<'_, AppState>) -> Result<(), String> {
    send_call(&state, ClientMessage::RoomActivityCommand { command }).await
}

// Register only under voice_transition so a stale login cannot invalidate the new one.
fn accept_room_attempt(state: &AppState, expected: u64, attempt: u64) -> Result<(), String> {
    if state.session_generation.load(Ordering::SeqCst) != expected
        || state.room_attempt.fetch_max(attempt, Ordering::SeqCst) >= attempt {
        return Err("Room request superseded".into());
    }
    Ok(())
}

#[tauri::command]
pub async fn join_voice_channel(
    expected_session: u64,
    attempt: u64,
    channel_id: String,
    short_id: u32,
    state: State<'_, AppState>,
    app_handle: AppHandle,
) -> Result<(), String> {
    let ch_uuid = Uuid::parse_str(&channel_id)
        .map_err(|e| format!("Invalid channel UUID: {}", e))?;
    {
        let _transition = state.voice_transition.lock().await;
        accept_room_attempt(&state, expected_session, attempt)?;
    }
    let bitrate_kbps = room_bitrate_kbps(&state, short_id).await;
    let _transition = state.voice_transition.lock().await;

    let tx_opt = state.control_tx.read().await.clone();
    let tx = tx_opt.ok_or_else(|| "Not connected via QUIC".to_string())?;

    if state.session_generation.load(Ordering::SeqCst) != expected_session
        || state.room_attempt.load(Ordering::SeqCst) != attempt { return Err("Session changed".into()); }
    let switching = *state.voice_uuid.read().await != Some(ch_uuid);
    let ack = state.voice_ack.read().await.clone().ok_or("Voice session unavailable")?;
    let conn = state.quic_connection.read().await.clone().ok_or("Disconnected")?;
    ack.join(&tx, &conn, ch_uuid).await?;
    *state.voice_uuid.write().await = Some(ch_uuid);
    *state.current_voice_channel.write().await = Some(short_id);
    state.set_music_room(Some(ch_uuid));
    state.mixer.lock().await.clear_playout();

    if switching {
        // Switching rooms ends our share and the share we watched there, as leaving does. The UI learns the ended generation from the event, even if the engine start below fails.
        if let Some(generation) = end_share_for_room_change(&state, &tx).await {
            let _ = app_handle.emit(
                "screen-share-ended",
                serde_json::json!({ "generation": generation, "reason": "room-changed" }),
            );
        }
        state.stop_watching().await;
    }

    // Start audio engine capture and playback. A ChannelUpdated that arrived while joining has already
    // updated the cache, so the cache is read again rather than trusting the value read before the join.
    let bitrate_kbps = match state.channel_bitrates.read().await.get(&short_id).copied() {
        Some(latest) => crate::audio_engine::voice_bitrate_kbps(Some(latest)),
        None => bitrate_kbps,
    };
    state.voice_bitrate_kbps.store(bitrate_kbps, Ordering::Relaxed);
    let mut engine = state.audio_engine.lock().await;
    if let Err(e) = engine.start(short_id, (*state).clone(), app_handle) {
        return Err(format!("Failed to start audio engine: {}", e));
    }
    crate::audio_engine::spawn_expected_loss_sampler((*state).clone(), short_id);

    info!("Joined voice channel {} (short_id: {}, {} kbit/s)", channel_id, short_id, bitrate_kbps);
    Ok(())
}

/// The bitrate of the voice channel with this short ID, clamped. The channel list is cached when
/// it is fetched and on `ChannelUpdated`; when a channel is not known yet, the list is fetched once.
async fn room_bitrate_kbps(state: &AppState, short_id: u32) -> u32 {
    if let Some(kbps) = state.channel_bitrates.read().await.get(&short_id).copied() {
        return crate::audio_engine::voice_bitrate_kbps(Some(kbps));
    }
    let api = state.api.read().await.clone();
    let Some(api) = api else {
        return crate::audio_engine::voice_bitrate_kbps(None);
    };
    // A join must not wait out the client's full request timeout for a bitrate; the default is used instead.
    let fetched = match tokio::time::timeout(LOOKUP_TIMEOUT, api.list_channels()).await {
        Ok(Ok(channels)) => {
            super::chat::remember_channel_bitrates(state, &channels).await;
            let cached = state.channel_bitrates.read().await.get(&short_id).copied();
            Ok(cached)
        }
        Ok(Err(e)) => Err(e.to_string()),
        Err(_) => Err("timed out".to_string()),
    };
    if let Err(reason) = &fetched {
        tracing::warn!("Could not fetch channel bitrates, using the default: {}", reason);
    }
    lookup_bitrate_kbps(fetched)
}

/// Longest a join waits for the channel list when the bitrate is not cached yet.
const LOOKUP_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(2);

/// The room bitrate for a channel lookup result: the channel's own value, or the default when the
/// channel is not listed or the lookup failed.
fn lookup_bitrate_kbps(lookup: Result<Option<u32>, String>) -> u32 {
    match lookup {
        Ok(Some(kbps)) => crate::audio_engine::voice_bitrate_kbps(Some(kbps)),
        Ok(None) | Err(_) => crate::audio_engine::voice_bitrate_kbps(None),
    }
}

/// Leaves the voice room: tells the server and stops our audio, share and viewing. Used by the
/// Leave command and when the app quits.
pub(crate) async fn leave_room(state: &AppState) {
    let _transition = state.voice_transition.lock().await;
    leave_locked(state).await;
}

async fn leave_locked(state: &AppState) {
    let tx_opt = state.control_tx.read().await.clone();
    if let Some(tx) = tx_opt {
        let _ = tx.send(ClientMessage::LeaveVoice).await;
    }

    state.audio_engine.lock().await.stop();
    // The server also ends the share on leave; this stops the capture thread.
    state.stop_screen_share();
    state.stop_watching().await;
    *state.current_voice_channel.write().await = None;
    *state.voice_uuid.write().await = None;
    state.set_music_room(None);
    state.mixer.lock().await.clear_playout();

    info!("Left voice channel");
}

#[tauri::command]
pub async fn leave_voice_channel(expected_session: u64, attempt: u64, state: State<'_, AppState>) -> Result<(), String> {
    let _transition = state.voice_transition.lock().await;
    accept_room_attempt(&state, expected_session, attempt)?;
    leave_locked(state.inner()).await;
    Ok(())
}

#[tauri::command]
pub async fn set_voice_state(
    muted: bool,
    deafened: bool,
    state: State<'_, AppState>,
) -> Result<(), String> {
    state.voice_settings.set_muted(muted);
    state.is_muted.store(muted, Ordering::SeqCst);
    state.is_deafened.store(deafened, Ordering::SeqCst);

    let tx_opt = state.control_tx.read().await.clone();
    if let Some(tx) = tx_opt {
        let _ = tx
            .send(ClientMessage::UpdateVoiceState { muted, deafened })
            .await;
    }

    info!("Voice state updated: muted={}, deafened={}", muted, deafened);
    Ok(())
}

#[tauri::command]
pub async fn get_audio_devices(state: State<'_, AppState>) -> Result<AudioDevicesDto, String> {
    let inputs = list_input_devices()
        .map_err(|e| format!("Failed to query inputs: {}", e))?
        .into_iter()
        .map(|d| AudioDeviceDto {
            name: d.name,
            is_default: d.is_default,
        })
        .collect();

    let outputs = list_output_devices()
        .map_err(|e| format!("Failed to query outputs: {}", e))?
        .into_iter()
        .map(|d| AudioDeviceDto {
            name: d.name,
            is_default: d.is_default,
        })
        .collect();

    let selection = state.audio_devices.read().map(|s| s.clone()).unwrap_or_default();
    Ok(AudioDevicesDto {
        inputs,
        outputs,
        selected_input: selection.input,
        selected_output: selection.output,
    })
}

/// Choose the microphone and speakers (`None` = system default). Takes effect immediately: if
/// the user is in a voice channel the audio streams are reopened on the new devices.
#[tauri::command]
pub async fn set_audio_devices(
    input: Option<String>,
    output: Option<String>,
    state: State<'_, AppState>,
    app_handle: AppHandle,
) -> Result<(), String> {
    let selection = AudioDeviceSelection::new(input, output);
    {
        let mut current = state
            .audio_devices
            .write()
            .map_err(|_| "Audio device settings are unavailable".to_string())?;
        if *current == selection {
            return Ok(());
        }
        *current = selection;
    }

    let _transition = state.voice_transition.lock().await;
    let channel = *state.current_voice_channel.read().await;
    if let Some(short_id) = channel {
        state
            .audio_engine
            .lock()
            .await
            .start(short_id, (*state).clone(), app_handle)
            .map_err(|e| format!("Failed to reopen audio devices: {}", e))?;
    }
    Ok(())
}

/// Spatial audio on or off: on, each voice is placed by its pan; off, plain mono.
#[tauri::command]
pub async fn set_spatial_audio(enabled: bool, state: State<'_, AppState>) -> Result<(), String> {
    state.mixer.lock().await.set_spatial(enabled);
    Ok(())
}

/// Place a voice between left (-1) and right (1).
#[tauri::command]
pub async fn set_speaker_pan(peer_id: u32, pan: f32, state: State<'_, AppState>) -> Result<(), String> {
    state.mixer.lock().await.set_speaker_pan(peer_id, pan);
    Ok(())
}

#[tauri::command]
pub async fn set_speaker_volume(
    peer_id: u32,
    volume: f32,
    state: State<'_, AppState>,
) -> Result<(), String> {
    let mut mixer = state.mixer.lock().await;
    mixer.set_speaker_volume(peer_id, volume);
    Ok(())
}

#[tauri::command]
pub async fn get_voice_settings(state: State<'_, AppState>) -> Result<VoiceSettingsDto, String> {
    Ok(state.voice_settings.snapshot())
}

/// Microphone volume, speech threshold, voice enhancement, push-to-talk and monitoring.
#[tauri::command]
pub async fn set_voice_settings(settings: VoiceSettingsDto, state: State<'_, AppState>) -> Result<(), String> {
    state.voice_settings.apply(&settings);
    Ok(())
}

/// Choose the key (e.g. "F8", "Control+Space") for `action`: `push_to_talk`, `toggle_mute` or
/// `toggle_deafen`. The keys work while the app is in the background. `None` removes the key.
#[tauri::command]
pub async fn set_hotkey(
    action: String,
    key: Option<String>,
    state: State<'_, AppState>,
    app_handle: AppHandle,
) -> Result<(), String> {
    let action = crate::hotkeys::HotkeyAction::parse(&action)
        .ok_or_else(|| format!("Unknown key action: {action}"))?;
    crate::hotkeys::set(&app_handle, &state, action, key.as_deref())
}

/// Record a few seconds of the processed microphone and play them back (nothing is sent to the
/// others meanwhile). Progress comes as `mic-test` events: `recording`, `playing`, `done`.
/// Outside a call the devices are opened just for the test and closed again afterwards.
#[tauri::command]
pub async fn test_microphone(
    seconds: Option<u32>,
    state: State<'_, AppState>,
    app_handle: AppHandle,
) -> Result<(), String> {
    use std::sync::atomic::Ordering;
    // Serialised with join/leave, so a local test never replaces a call that just started.
    let _transition = state.voice_transition.lock().await;
    if state.is_muted.load(Ordering::SeqCst) {
        return Err("Unmute yourself first".to_string());
    }
    let in_call = state.current_voice_channel.read().await.is_some();
    let mut engine = state.audio_engine.lock().await;
    if in_call && !engine.is_running() {
        return Err("Voice audio is not running. Rejoin the voice channel to retry.".to_string());
    }
    state.mic_test_request.store(seconds.unwrap_or(3).clamp(1, 10), Ordering::SeqCst);
    if !in_call {
        engine
            .start_local_mic_test((*state).clone(), app_handle)
            .map_err(|e| format!("Failed to open the audio devices: {}", e))?;
    }
    Ok(())
}

#[tauri::command]
pub fn start_audio_diagnostics(state: State<'_, AppState>) {
    state.audio_diagnostics.start();
}

#[tauri::command]
pub fn stop_audio_diagnostics(state: State<'_, AppState>) {
    state.audio_diagnostics.stop();
}

#[tauri::command]
pub fn get_audio_diagnostics(state: State<'_, AppState>) -> Result<String, String> {
    state.audio_diagnostics.report().map_err(|error| error.to_string())
}

#[cfg(test)]
mod room_change_tests {
    use super::*;

    #[test]
    fn stale_voice_operations_cannot_override_a_newer_transition() {
        let state = AppState::new();
        assert!(accept_room_attempt(&state, 0, 3).is_ok());
        assert!(accept_room_attempt(&state, 0, 2).is_err());
        assert!(accept_room_attempt(&state, 1, 200).is_err());
        assert!(accept_room_attempt(&state, 0, 4).is_ok());
    }

    #[test]
    fn a_failed_or_slow_channel_lookup_joins_at_the_default_bitrate() {
        assert_eq!(lookup_bitrate_kbps(Ok(Some(96))), 96);
        assert_eq!(lookup_bitrate_kbps(Ok(Some(500))), 128);
        assert_eq!(lookup_bitrate_kbps(Ok(None)), 64, "channel not in the list");
        assert_eq!(lookup_bitrate_kbps(Err("timed out".to_string())), 64);
    }

    #[tokio::test]
    async fn room_change_ends_our_share_once_and_reports_its_generation() {
        let state = AppState::new();
        let generation = state.begin_screen_share().unwrap();
        let (tx, mut rx) = tokio::sync::mpsc::channel(8);
        assert_eq!(end_share_for_room_change(&state, &tx).await, Some(generation));
        assert!(matches!(rx.recv().await, Some(ClientMessage::StopScreenShare)));
        assert_eq!(end_share_for_room_change(&state, &tx).await, None);
        assert!(rx.try_recv().is_err(), "no second StopScreenShare when nothing was shared");
    }
}
