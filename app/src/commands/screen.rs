//! Screen sharing control and WebCodecs channel registration.

#[cfg(windows)]
mod game;

use std::sync::atomic::Ordering;

use finch_client_core::screen::{encoded_size_within, AudioPacketSource, ScreenAudioForwarder, FirstFrame, FrameSource, MonitorSource, ScreenSharer, ShareConfig, PictureState, ShareHooks, ShareStats, WindowSource};
#[cfg(windows)]
use finch_client_core::screen::WgcSource;
use finch_protocol::messages::ClientMessage;
use finch_protocol::models::VideoCodec;
use finch_screen::{capture_monitor, capture_window, list_monitors, list_windows, thumbnail_jpeg, window_process_id, AudioSourceKind, ScreenAudioCapturer, ScreenAudioConfig, ThumbnailCache, WindowInfo};
use serde::Serialize;
use std::time::Duration;
use tauri::{AppHandle, Emitter, State};
use tracing::info;
use uuid::Uuid;

use crate::state::{AppState, ScreenShareReservation};

/// 60 FPS only when asked for; every other request (including none) shares at 30.
fn share_fps(requested: Option<u8>) -> u8 {
    if requested == Some(60) { 60 } else { 30 }
}

/// Keep arbitrary IPC values out of the encoder. Other callers retain automatic sizing.
fn share_bitrate(bitrate_kbps: Option<u32>) -> Option<u32> {
    match bitrate_kbps {
        Some(rate @ (2_000 | 4_000 | 6_000 | 8_000 | 10_000 | 12_000)) => Some(rate * 1_000),
        _ => None,
    }
}

/// How long a capture session may take to show its first picture before it counts as having none yet.
const FIRST_PICTURE_WAIT: Duration = Duration::from_secs(2);

/// A capture session that can be asked for its first picture.
#[cfg(any(windows, test))]
trait PictureSession: FrameSource {
    fn first_frame(&mut self, wait: Duration) -> FirstFrame;
}

#[cfg(windows)]
impl PictureSession for WgcSource {
    fn first_frame(&mut self, wait: Duration) -> FirstFrame {
        WgcSource::first_frame(self, wait)
    }
}

/// Starts a share from a capture session. A picture gives the size of the picture. A window with no
/// picture yet (minimized) starts anyway, at the size it restores to, or the primary screen's size.
/// `None` means the session cannot be used and the snapshot capture should take over.
#[cfg(any(windows, test))]
fn start_picture_session<S: PictureSession>(
    mut session: S,
    is_window: bool,
    id: u32,
    restore_size: impl Fn(u32) -> Option<(u32, u32)>,
    primary_size: impl FnOnce() -> Option<(u32, u32)>,
) -> Option<(Box<dyn FrameSource>, u32, u32)> {
    match session.first_frame(FIRST_PICTURE_WAIT) {
        FirstFrame::Frame(frame) => Some((Box::new(session), frame.width, frame.height)),
        FirstFrame::NotYet if is_window => {
            let (width, height) = restore_size(id).or_else(primary_size)?;
            Some((Box::new(session), width, height))
        }
        // A screen with no picture, or a session that closed: the snapshot capture decides.
        FirstFrame::NotYet | FirstFrame::Closed => None,
    }
}

/// The size of the primary screen, for a window that has never shown a picture.
#[cfg(windows)]
fn primary_monitor_size() -> Option<(u32, u32)> {
    list_monitors().ok()?.into_iter().find(|m| m.is_primary).map(|m| (m.width, m.height))
}

/// The size a minimized window returns to (its normal placement), from the window handle.
#[cfg(windows)]
fn window_restore_size(id: u32) -> Option<(u32, u32)> {
    use windows_sys::Win32::UI::WindowsAndMessaging::{GetWindowPlacement, WINDOWPLACEMENT};
    // SAFETY: WINDOWPLACEMENT is plain data, and GetWindowPlacement writes it before it is read.
    let mut placement: WINDOWPLACEMENT = unsafe { std::mem::zeroed() };
    placement.length = std::mem::size_of::<WINDOWPLACEMENT>() as u32;
    // SAFETY: the handle is only queried; a stale handle makes the call fail, which is handled.
    if unsafe { GetWindowPlacement(id as usize as _, &mut placement) } == 0 {
        return None;
    }
    let rect = placement.rcNormalPosition;
    let width = u32::try_from(rect.right.saturating_sub(rect.left)).ok().filter(|w| *w > 0)?;
    let height = u32::try_from(rect.bottom.saturating_sub(rect.top)).ok().filter(|h| *h > 0)?;
    Some((width, height))
}

/// Without Windows there is no minimized window to restore, so the primary size is used.
#[cfg(not(windows))]
fn window_restore_size(_id: u32) -> Option<(u32, u32)> {
    None
}

/// Keep a reopened window tied to its initial owner.
#[cfg(windows)]
fn owner(id: u32) -> Option<u32> {
    let mut pid = 0;
    // SAFETY: this queries the OS without dereferencing the untrusted window handle.
    unsafe { windows_sys::Win32::UI::WindowsAndMessaging::GetWindowThreadProcessId(id as usize as _, &mut pid) };
    (pid != 0).then_some(pid)
}

/// The name of a display output, such as `\\\\.\\DISPLAY1`. It outlives the handle, which changes when
/// displays are connected, disconnected or rearranged.
#[cfg(windows)]
fn monitor_device(handle: windows_sys::Win32::Graphics::Gdi::HMONITOR) -> Option<[u16; 32]> {
    use windows_sys::Win32::Graphics::Gdi::{GetMonitorInfoW, MONITORINFOEXW};
    let mut info = MONITORINFOEXW::default();
    info.monitorInfo.cbSize = std::mem::size_of::<MONITORINFOEXW>() as u32;
    // SAFETY: the size tells Windows that the extended structure follows; the handle is only queried.
    (unsafe { GetMonitorInfoW(handle, (&raw mut info).cast()) } != 0).then_some(info.szDevice)
}

/// The current id of the display output `device`, once it is connected again.
#[cfg(windows)]
fn find_monitor(device: &[u16; 32]) -> Option<u32> {
    list_monitors().ok()?.into_iter().map(|monitor| monitor.id)
        .find(|&id| monitor_device(id as usize as _).as_ref() == Some(device))
}

#[cfg(windows)]
fn fullscreen(monitor: bool, id: u32, pid: Option<u32>) -> Option<bool> {
    use windows_sys::Win32::{
        Foundation::{POINT, RECT},
        Graphics::Gdi::{ClientToScreen, GetMonitorInfoW, MonitorFromWindow, MONITORINFO, MONITOR_DEFAULTTONULL},
        UI::WindowsAndMessaging::{GetClientRect, GetForegroundWindow, IsIconic},
    };
    if !monitor && (pid.is_none() || owner(id) != pid) { return None; }
    // SAFETY: Win32 validates each handle. All outputs live on the stack for the calls.
    unsafe {
        let window = GetForegroundWindow();
        let display = if monitor { id as usize as _ } else { MonitorFromWindow(window, MONITOR_DEFAULTTONULL) };
        let mut info = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
        if GetMonitorInfoW(display, &mut info) == 0 {
            return if monitor { None } else { Some(false) };
        }
        if window.is_null() || (!monitor && window as usize as u32 != id) || IsIconic(window) != 0 {
            return Some(false);
        }
        let mut bounds = RECT::default();
        let mut origin = POINT::default();
        if GetClientRect(window, &mut bounds) == 0 || ClientToScreen(window, &mut origin) == 0 {
            return Some(false);
        }
        let rect = info.rcMonitor;
        Some(origin.x <= rect.left && origin.y <= rect.top
            && origin.x.saturating_add(bounds.right) >= rect.right
            && origin.y.saturating_add(bounds.bottom) >= rect.bottom)
    }
}

/// Which program a window belongs to now, where that can be told.
fn window_owner(id: u32) -> Option<u32> {
    #[cfg(windows)]
    { owner(id) }
    #[cfg(not(windows))]
    { let _ = id; None }
}

fn still_owned(expected: Option<u32>, actual: Option<u32>) -> Result<(), String> {
    match (expected, actual) {
        (Some(expected), Some(actual)) if expected != actual => {
            Err("The selected window is gone. Refresh the list and choose again.".into())
        }
        _ => Ok(()),
    }
}

fn open_source(kind: &str, id: u32, fps: u8) -> Result<(Box<dyn FrameSource>, u32, u32), String> {
    #[cfg(windows)]
    {
        if kind == "game" { return game::open(id, fps); }
        let monitor = kind == "monitor";
        let pid = if monitor { None } else { owner(id) };
        let device = if monitor { monitor_device(id as usize as _) } else { None };
        let active = fullscreen(monitor, id, pid).ok_or("The selected source disappeared")?;
        // Exclusive mode may not yield even a first WGC/snapshot picture. Start
        // directly from the selected output's dimensions in that case.
        let (initial, width, height): (Box<dyn FrameSource>, _, _) = if monitor && active {
            let display = list_monitors().map_err(|e| e.to_string())?.into_iter()
                .find(|m| m.id == id).ok_or("The selected monitor disappeared")?;
            (Box::new(MonitorSource(id as usize)), display.width, display.height)
        } else {
            open_source_with(kind, id, fps, window_restore_size)?
        };
        let source = finch_client_core::screen::RecoveringSource::new(id, fps, monitor, initial,
            Box::new(move |id| fullscreen(monitor, id, pid)),
            Box::new(move || find_monitor(device.as_ref()?)));
        Ok((Box::new(source), width, height))
    }
    #[cfg(not(windows))]
    open_source_with(kind, id, fps, window_restore_size)
}

/// Prime graphics capture, falling back to snapshots if unavailable.
fn open_source_with(kind: &str, id: u32, fps: u8, restore_size: impl Fn(u32) -> Option<(u32, u32)>) -> Result<(Box<dyn FrameSource>, u32, u32), String> {
    if kind != "monitor" && kind != "window" {
        return Err(format!("Unknown screen source kind: {kind}"));
    }
    #[cfg(windows)]
    {
        let session = if kind == "monitor" { WgcSource::monitor(id, fps) } else { WgcSource::window(id, fps) };
        match session {
            Ok(session) => {
                if let Some(started) = start_picture_session(session, kind == "window", id, restore_size, primary_monitor_size) {
                    return Ok(started);
                }
            }
            Err(e) => tracing::warn!("Windows Graphics Capture is not available for {kind} {id} ({e}); using snapshot capture"),
        }
    }
    #[cfg(not(windows))]
    let _ = (&restore_size, fps);
    let mut source: Box<dyn FrameSource> = if kind == "monitor" { Box::new(MonitorSource(id as usize)) } else { Box::new(WindowSource(id)) };
    let frame = source.next_frame()?;
    Ok((source, frame.width, frame.height))
}

/// Windows offered in the share picker: a named window with a size, or a minimized one whatever its
/// size (a minimized window reports a zero size).
fn shareable(window: &WindowInfo) -> bool {
    !window.title.is_empty() && (window.is_minimized || (window.width > 0 && window.height > 0))
}

/// One decimal place, as the statistics show it.
fn round1(value: f32) -> f32 {
    (value * 10.0).round() / 10.0
}

#[derive(Serialize)]
pub struct MonitorDto {
    pub id: u32,
    pub name: String,
    pub width: u32,
    pub height: u32,
    pub is_primary: bool,
}

#[derive(Serialize)]
pub struct WindowDto {
    pub id: u32,
    pub title: String,
    pub app_name: String,
    pub width: u32,
    pub height: u32,
    pub is_minimized: bool,
    /// Sent back when the share starts, so a reused window handle is noticed.
    pub pid: Option<u32>,
}

#[derive(Serialize)]
pub struct ScreenSourcesDto {
    pub monitors: Vec<MonitorDto>,
    pub windows: Vec<WindowDto>,
}

/// Monitors and windows that can be shared.
#[tauri::command]
pub async fn list_screen_sources() -> Result<ScreenSourcesDto, String> {
    tokio::task::spawn_blocking(|| {
        let monitors = list_monitors()
            .map_err(|e| format!("Could not list monitors: {e}"))?
            .into_iter()
            .map(|m| MonitorDto { id: m.id, name: m.name, width: m.width, height: m.height, is_primary: m.is_primary })
            .collect();
        // Window listing can fail on its own (e.g. no permission); monitors still work.
        let windows = list_windows()
            .unwrap_or_default()
            .into_iter()
            .filter(shareable)
            .map(|w| WindowDto { id: w.id, title: w.title, app_name: w.app_name, width: w.width, height: w.height, is_minimized: w.is_minimized, pid: window_owner(w.id) })
            .collect();
        Ok(ScreenSourcesDto { monitors, windows })
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Probe activation as well as the version: some Windows builds pass the version gate
/// but do not implement process loopback. Never promise exclusion on those machines.
#[tauri::command]
pub async fn process_loopback_supported() -> bool {
    #[cfg(windows)]
    {
        tokio::task::spawn_blocking(|| {
            finch_screen::process_loopback::process_loopback_supported()
                && finch_screen::process_loopback::ProcessLoopback::start(std::process::id(), false, |_| {}).is_ok()
        }).await.unwrap_or(false)
    }
    #[cfg(not(windows))]
    { false }
}

fn scope_to_source(scope: Option<&str>, kind: &str, window_pid: Option<u32>) -> AudioSourceKind {
    match (scope, kind, window_pid) {
        (Some("window"), "window", Some(pid)) => AudioSourceKind::OnlyProcess(pid),
        // The person was told that this includes the voices of the room.
        (Some("device"), ..) => AudioSourceKind::Device,
        _ => AudioSourceKind::AllExceptSelf,
    }
}

fn requested_audio_source(scope: Option<&str>, kind: &str, window_pid: Option<u32>) -> Result<AudioSourceKind, String> {
    if scope == Some("window") && kind == "window" && window_pid.is_none() {
        return Err("window-audio-unavailable".into());
    }
    Ok(scope_to_source(scope, kind, window_pid))
}

/// The reason the interface shows for sound that did not start.
fn audio_failure(source: &AudioSourceKind, error: String) -> String {
    if *source == AudioSourceKind::AllExceptSelf {
        tracing::warn!("Screen sound without FinchSpeak is unavailable: {error}");
        return "sound-exclusion-unavailable".into();
    }
    error
}

/// Reserve before any await, including membership reads and the first frame.
async fn prepare_screen_share<T, F: std::future::Future<Output = Result<T, String>>>(
    state: &AppState,
    attempt_id: u64,
    prepare: impl FnOnce(u64) -> F,
) -> Result<(ScreenShareReservation, T), String> {
    let reservation = state.reserve_screen_attempt(attempt_id)?;
    let prepared = prepare(reservation.generation()).await?;
    state.with_screen_share(reservation.generation(), || Ok(()))?;
    Ok((reservation, prepared))
}

/// Publish membership-dependent controls in the same order as stop/leave/logout.
async fn announce_screen_share(
    state: &AppState,
    generation: u64,
    channel_id: u32,
    session_generation: u64,
    tx: &tokio::sync::mpsc::Sender<ClientMessage>,
    announcement: ClientMessage,
    install: impl FnOnce() -> Result<(), String>,
) -> Result<(), String> {
    let _transition = state.voice_transition.lock().await;
    if *state.current_voice_channel.read().await != Some(channel_id)
        || state.session_generation.load(Ordering::SeqCst) != session_generation {
        return Err("screen-share-ended-before-start".into());
    }
    let permit = tx.reserve().await.map_err(|e| format!("Failed to announce the screen share: {e}"))?;
    state.with_screen_share(generation, || {
        permit.send(announcement);
        install()
    })
}

/// Keep the control transition locked through joining, Stop, and the end event.
/// A newer generation may reserve preflight meanwhile, but cannot publish Start.
///
/// A room change can hold the transition for seconds, so pictures and sound stop before waiting for it.
pub(crate) async fn finish_screen_share(state: &AppState, generation: Option<u64>, on_stopped: impl FnOnce(u64)) -> bool {
    let Some(generation) = generation.or_else(|| state.screen_share_generation().ok()) else { return false };
    state.halt_screen_share(generation);
    let _transition = state.voice_transition.lock().await;
    let tx = state.control_tx.read().await.clone();
    // Joining the workers waits for the encoder, and briefly for a source that hangs.
    let worker = state.clone();
    let stopped = tokio::task::spawn_blocking(move || worker.stop_screen_share_generation(generation)).await.unwrap_or(false);
    if stopped {
        if let Some(tx) = tx { let _ = tx.send(ClientMessage::StopScreenShare).await; }
        on_stopped(generation);
    }
    stopped
}

/// The server refused our share: it never existed for anybody else, so it ends here as well.
pub(crate) async fn end_refused_share(state: &AppState, on_stopped: impl FnOnce(u64)) {
    finish_screen_share(state, None, on_stopped).await;
}

pub(crate) fn is_share_refusal(code: u16, message: &str) -> bool {
    code == 429 && message.contains("too many screen shares")
}

/// Start sharing a monitor or window. The returned generation also tags its end
/// event, so a queued event or invoke reply cannot resurrect/hide another share.
#[tauri::command]
#[allow(clippy::too_many_arguments)] // Preserve the flat IPC arguments used by existing clients.
pub async fn start_screen_share(
    attempt_id: u64,
    expected_session: Option<u64>,
    kind: String,
    id: u32,
    with_audio: Option<bool>,
    audio_scope: Option<String>,
    fps: Option<u8>,
    bitrate_kbps: Option<u32>,
    expected_pid: Option<u32>,
    state: State<'_, AppState>,
    app_handle: AppHandle,
) -> Result<u64, String> {
    let fps = share_fps(fps);
    let preflight_state = (*state).clone();
    let source_kind = kind.clone();
    let (reservation, (source, width, height, short_id, tx, connection, sender_peer_id, session_generation)) =
        prepare_screen_share(&state, attempt_id, move |generation| async move {
            let (short_id, tx, connection, sender_peer_id, session_generation) = {
                let _transition = preflight_state.voice_transition.lock().await;
                preflight_state.with_screen_share(generation, || Ok(()))?;
                if expected_session.is_some_and(|expected| expected != preflight_state.session_generation.load(Ordering::SeqCst)) {
                    return Err("screen-share-ended-before-start".into());
                }
                let short_id = (*preflight_state.current_voice_channel.read().await)
                    .ok_or_else(|| "Join a voice channel before sharing your screen".to_string())?;
                let tx = preflight_state.control_tx.read().await.clone().ok_or_else(|| "Not connected via QUIC".to_string())?;
                let connection = preflight_state.quic_connection.read().await.clone().ok_or_else(|| "Not connected via QUIC".to_string())?;
                (short_id, tx, connection, preflight_state.session_peer_id.load(Ordering::SeqCst), preflight_state.session_generation.load(Ordering::SeqCst))
            };
            let (source, width, height) = tokio::task::spawn_blocking(move || {
                // Windows reuses handles: the one from the list may belong to another program by now.
                if source_kind != "monitor" { still_owned(expected_pid, window_owner(id))?; }
                open_source(&source_kind, id, fps)
            })
                .await.map_err(|e| e.to_string())?
                .map_err(|e| format!("Could not capture the screen: {e}"))?;
            let (max_w, max_h) = ShareConfig { fps, bitrate_bps: share_bitrate(bitrate_kbps) }.size_limit();
            let (width, height) = encoded_size_within(width, height, max_w, max_h);
            Ok((source, width, height, short_id, tx, connection, sender_peer_id, session_generation))
        }).await?;
    let generation = reservation.generation();
    let epoch = (generation % u64::from(finch_protocol::media::SCREEN_EPOCH_MASK) + 1) as u8;
    let audio_app_handle = app_handle.clone();
    let stats_app_handle = app_handle.clone();
    let fallback_app_handle = app_handle.clone();
    let runtime = tokio::runtime::Handle::current();
    let on_end = {
        let state = (*state).clone();
        let runtime = runtime.clone();
        move |reason: String| {
            runtime.spawn(async move {
                finish_screen_share(&state, Some(generation), move |generation| {
                    let _ = app_handle.emit("screen-share-ended", serde_json::json!({ "generation": generation, "reason": reason }));
                }).await;
            });
        }
    };
    let audio_connection = connection.clone();
    announce_screen_share(&state, generation, short_id, session_generation, &tx,
        ClientMessage::StartScreenShare { epoch, codec: VideoCodec::H264, width, height, fps }, || {
            let hooks = ShareHooks {
                epoch,
                on_stats: Some(Box::new(move |stats: ShareStats| {
                    let _ = stats_app_handle.emit("screen-share-stats", serde_json::json!({
                        "generation": generation,
                        "fresh_frames": stats.fresh_frames,
                        "attempted_frames": stats.attempted_frames,
                        "skipped_frames": stats.skipped_frames,
                        "captured_fps": round1(stats.captured_fps),
                        "encoded_fps": round1(stats.encoded_fps),
                        "width": stats.width,
                        "height": stats.height,
                        "target_bitrate_kbps": stats.target_bitrate_kbps,
                        "dropped_frames": stats.dropped_frames,
                        "sent_fps": round1(stats.sent_fps),
                        "encode_ms": round1(stats.encode_ms),
                        "bitrate_kbps": stats.bitrate_kbps,
                        "target_fps": stats.target_fps,
                        "replaced_frames": stats.replaced_frames,
                        "watched": stats.watched,
                        "picture": match stats.picture {
                            PictureState::Waiting => "waiting",
                            PictureState::Black => "black",
                            PictureState::Live => "live",
                        },
                    }));
                })),
                on_fps_fallback: Some(Box::new(move |fallback_fps: u8| {
                    let _ = fallback_app_handle.emit("screen-share-fps-fallback", serde_json::json!({ "generation": generation, "fps": fallback_fps }));
                })),
            };
            let sharer = ScreenSharer::start_with_hooks(connection, runtime, short_id, sender_peer_id,
                ShareConfig { fps, bitrate_bps: share_bitrate(bitrate_kbps) }, source, hooks, on_end);
            *state.screen_sharer.lock().map_err(|_| "screen share state poisoned".to_string())? = Some(sharer);
            Ok(())
        }).await?;

    if with_audio.unwrap_or(false) {
        let audio_kind = if kind == "game" { "window" } else { kind.as_str() };
        let window_pid = if audio_kind == "window" && audio_scope.as_deref() == Some("window") {
            tokio::task::spawn_blocking(move || window_process_id(id)).await.unwrap_or(None)
        } else { None };
        let audio_source = requested_audio_source(audio_scope.as_deref(), audio_kind, window_pid);
        let (lost_state, lost_app_handle) = ((*state).clone(), audio_app_handle.clone());
        let source_app_handle = audio_app_handle.clone();
        let source_state = (*state).clone();
        let started = ScreenAudioForwarder::start_with_end(audio_connection, epoch, move || {
            let source = audio_source?;
            let config = ScreenAudioConfig { source: source.clone(), channel_id: short_id, sender_peer_id, ..ScreenAudioConfig::default() };
            ScreenAudioCapturer::start(config).map_err(|e| audio_failure(&source, e.to_string()))
                .and_then(|capturer| source_state.with_screen_share(generation, || {
                    let source = match capturer.source() {
                        AudioSourceKind::AllExceptSelf => "all-except-self",
                        AudioSourceKind::OnlyProcess(_) => "only-process",
                        AudioSourceKind::Device => "device",
                    };
                    let _ = source_app_handle.emit("screen-audio-source", serde_json::json!({ "generation": generation, "source": source }));
                    Ok(Box::new(capturer) as Box<dyn AudioPacketSource>)
                }))
        }, move || {
            let _ = lost_state.with_screen_share(generation, || {
                let _ = lost_app_handle.emit("screen-audio-failed", serde_json::json!({ "generation": generation, "reason": "sound-source-lost" }));
                Ok(())
            });
        });
        match started {
            Ok(forwarder) => state.with_screen_share(generation, || {
                *state.screen_audio.lock().map_err(|_| "screen share state poisoned".to_string())? = Some(forwarder);
                Ok(())
            })?,
            Err(e) => state.with_screen_share(generation, || {
                let _ = audio_app_handle.emit("screen-audio-failed", serde_json::json!({ "generation": generation, "reason": e }));
                Ok(())
            })?,
        }
    }
    state.with_screen_share(generation, || Ok(()))?;
    info!("Started sharing {kind} {id} ({width}x{height})");
    Ok(reservation.commit())
}

async fn cancel_attempt(state: &AppState, attempt_id: u64) -> Result<(), String> {
    if let Some(generation) = state.cancel_screen_attempt(attempt_id)? {
        finish_screen_share(state, Some(generation), |_| {}).await;
    }
    Ok(())
}

#[tauri::command]
pub async fn cancel_screen_share(attempt_id: u64, state: State<'_, AppState>) -> Result<(), String> {
    cancel_attempt(&state, attempt_id).await
}

#[tauri::command]
pub async fn stop_screen_share(state: State<'_, AppState>) -> Result<(), String> {
    if finish_screen_share(&state, None, |_| {}).await { info!("Stopped sharing the screen"); }
    Ok(())
}

/// Limits the wait for the full ready/confirmed exchange, including a lost connection.
const SUBSCRIPTION_TIMEOUT: Duration = Duration::from_secs(5);

#[tauri::command]
pub async fn subscribe_screen_share(
    target_user_id: String,
    target_peer_id: u32,
    attempt_id: u64,
    expected_session: Option<u64>,
    on_frame: tauri::ipc::Channel<tauri::ipc::InvokeResponseBody>,
    state: State<'_, AppState>,
) -> Result<(), String> {
    let user_id = Uuid::parse_str(&target_user_id).map_err(|e| format!("Invalid UUID: {e}"))?;
    watch_screen(&state, user_id, target_peer_id, attempt_id, expected_session, on_frame).await
}

async fn watch_screen(
    state: &AppState,
    user_id: Uuid,
    peer_id: u32,
    attempt_id: u64,
    expected_session: Option<u64>,
    on_frame: tauri::ipc::Channel<tauri::ipc::InvokeResponseBody>,
) -> Result<(), String> {
    let reply = {
        let _transition = state.voice_transition.lock().await;
        let mut watch = state.screen_watch.lock().await;
        let generation = state.session_generation.load(Ordering::SeqCst);
        if expected_session.is_some_and(|expected| expected != generation) || attempt_id <= watch.last_attempt {
            return Err("screen-watch-cancelled".into());
        }
        watch.last_attempt = attempt_id;
        if !state.screen_peer_supported.load(Ordering::SeqCst) {
            return Err("screen-peer-unavailable".into());
        }
        let tx = state.control_tx.read().await.clone().ok_or("Not connected via QUIC")?;
        if let Some(previous) = watch.current.take() {
            state.clear_watch_receiver().await;
            send_unsubscribe(&tx, previous.peer_id).await?;
        }
        let (result, reply) = tokio::sync::oneshot::channel();
        *state.video_channel.write().await = Some(on_frame);
        watch.current = Some(crate::state::ScreenWatch {
            attempt_id, generation, user_id, peer_id, ready: false, result: Some(result),
        });
        if tx.try_send(ClientMessage::SubscribeScreenPeer {
            target_user_id: user_id, target_peer_id: peer_id, attempt_id,
        }).is_err() {
            watch.current = None;
            state.clear_watch_receiver().await;
            return Err("screen-share-unavailable".into());
        }
        reply
    };

    match tokio::time::timeout(SUBSCRIPTION_TIMEOUT, reply).await {
        Ok(Ok(())) => Ok(()),
        Ok(Err(_)) => Err("screen-share-unavailable".into()),
        Err(_) => {
            let _ = unsubscribe_watched_share(state, user_id, peer_id, attempt_id).await;
            Err("screen-share-unavailable".into())
        }
    }
}

/// A first IDR can arrive independently of the final result. Install the expected epoch and
/// enable the registered receiver before the server starts forwarding any media.
pub(crate) async fn prepare_watched_share(state: &AppState, attempt_id: u64, peer_id: u32, epoch: Option<u8>) {
    let mut watch = state.screen_watch.lock().await;
    let generation = state.session_generation.load(Ordering::SeqCst);
    let Some(target) = watch.current.as_mut().filter(|target| {
        target.attempt_id == attempt_id && target.peer_id == peer_id && target.generation == generation && !target.ready
    }) else { return };
    if let Some(epoch) = epoch
        && let Some(tx) = state.control_tx.read().await.clone()
    {
        state.screen_viewer.lock().await.expect_epoch(epoch);
        if tx.try_send(ClientMessage::ConfirmScreenSubscription {
            target_user_id: target.user_id, target_peer_id: peer_id, attempt_id, epoch,
        }).is_ok() {
            target.ready = true;
            state.viewing_peer.store(peer_id, Ordering::SeqCst);
            return;
        }
    }
    watch.current = None;
    state.clear_watch_receiver().await;
}

pub(crate) async fn confirm_watched_share(state: &AppState, attempt_id: u64, peer_id: u32, accepted: bool) {
    let mut watch = state.screen_watch.lock().await;
    let generation = state.session_generation.load(Ordering::SeqCst);
    let Some(target) = watch.current.as_mut().filter(|target| {
        target.attempt_id == attempt_id && target.peer_id == peer_id && target.generation == generation && target.ready
    }) else { return };
    if accepted {
        if let Some(result) = target.result.take() { let _ = result.send(()); }
    } else {
        watch.current = None;
        state.clear_watch_receiver().await;
    }
}

#[tauri::command]
pub async fn unsubscribe_screen_share(
    target_user_id: String,
    target_peer_id: u32,
    attempt_id: u64,
    state: State<'_, AppState>,
) -> Result<(), String> {
    let user_id = Uuid::parse_str(&target_user_id).map_err(|e| format!("Invalid UUID: {e}"))?;
    unsubscribe_watched_share(&state, user_id, target_peer_id, attempt_id).await
}

/// A cancellation can reach native code before its subscribe command. Also, a delayed unsubscribe
/// for the same peer must never affect a newer attempt.
async fn unsubscribe_watched_share(state: &AppState, user_id: Uuid, peer_id: u32, attempt_id: u64) -> Result<(), String> {
    let mut watch = state.screen_watch.lock().await;
    watch.last_attempt = watch.last_attempt.max(attempt_id);
    if !watch.current.as_ref().is_some_and(|target| {
        target.attempt_id == attempt_id && target.user_id == user_id && target.peer_id == peer_id
    }) {
        return Ok(());
    }
    watch.current = None;
    state.clear_watch_receiver().await;
    let Some(tx) = state.control_tx.read().await.clone() else { return Ok(()) };
    send_unsubscribe(&tx, peer_id).await
}

/// Attempt numbers from here on belong to [`probe_screen_shares`], not to a person watching.
pub(crate) const PROBE_ATTEMPT: u64 = 1 << 62;

/// Ask who shares a screen in the room we have just entered. The server announces starts and ends
/// only to the people inside, so what we knew before may be wrong. A subscription that is never
/// confirmed answers exactly that and forwards nothing. The replies become `screen-share-state` events.
#[tauri::command]
pub async fn probe_screen_shares(peers: Vec<(Uuid, u32)>, state: State<'_, AppState>) -> Result<(), String> {
    probe_shares(&state, peers).await
}

async fn probe_shares(state: &AppState, peers: Vec<(Uuid, u32)>) -> Result<(), String> {
    if !state.screen_peer_supported.load(Ordering::SeqCst) { return Ok(()); }
    let tx = state.control_tx.read().await.clone().ok_or("Not connected via QUIC")?;
    for (target_user_id, target_peer_id) in peers.into_iter().take(64) {
        let attempt_id = PROBE_ATTEMPT | u64::from(target_peer_id);
        tx.send(ClientMessage::SubscribeScreenPeer { target_user_id, target_peer_id, attempt_id }).await
            .map_err(|_| "Not connected via QUIC".to_string())?;
    }
    Ok(())
}

async fn send_unsubscribe(tx: &tokio::sync::mpsc::Sender<ClientMessage>, peer_id: u32) -> Result<(), String> {
    tokio::time::timeout(SUBSCRIPTION_TIMEOUT, tx.send(ClientMessage::UnsubscribeScreenPeer { target_peer_id: peer_id }))
        .await.map_err(|_| "Could not stop forwarding this screen share".to_string())?
        .map_err(|_| "Not connected via QUIC".to_string())
}

#[tauri::command]
pub fn ack_video_frame(ticket: u32, state: State<'_, AppState>) {
    if let Ok(mut queue) = state.video_backlog.lock() { queue.ack(ticket); }
}

#[tauri::command]
pub async fn request_idr_keyframe(
    target_peer_id: u32,
    state: State<'_, AppState>,
) -> Result<(), String> {
    let tx_opt = state.control_tx.read().await.clone();
    let tx = tx_opt.ok_or_else(|| "Not connected via QUIC".to_string())?;

    // The interface sees only that the picture stopped. Whether the link is behind it is known here.
    let loss;
    {
        let mut viewer = state.screen_viewer.lock().await;
        if state.viewing_peer.load(Ordering::SeqCst) != target_peer_id { return Ok(()); }
        loss = viewer.reset_decoder();
        if !viewer.take_keyframe_request(std::time::Instant::now()) { return Ok(()); }
    }
    tx.send(ClientMessage::RequestKeyframe { target_peer_id, loss })
        .await
        .map_err(|e| format!("Failed to send keyframe request: {}", e))?;

    info!("Requested IDR keyframe from peer {}", target_peer_id);
    Ok(())
}


#[cfg(test)]
mod watch_tests {
    use super::*;
    use finch_protocol::media::MediaHeader;
    use tauri::ipc::Channel;
    use tokio::sync::mpsc;

    #[tokio::test]
    async fn first_keyframe_can_arrive_before_the_final_confirmation() {
        let state = AppState::new();
        let (control, mut sent) = mpsc::channel(8);
        *state.control_tx.write().await = Some(control);
        state.screen_peer_supported.store(true, Ordering::SeqCst);
        let user = Uuid::new_v4();
        let viewer = state.clone();
        let watch = tokio::spawn(async move {
            watch_screen(&viewer, user, 5, 1, Some(0), Channel::new(|_| Ok(()))).await
        });

        assert!(matches!(sent.recv().await, Some(ClientMessage::SubscribeScreenPeer {
            target_peer_id: 5, attempt_id: 1, ..
        })));
        assert!(state.video_channel.read().await.is_some());
        assert_eq!(state.viewing_peer.load(Ordering::SeqCst), 0);
        prepare_watched_share(&state, 1, 5, Some(4)).await;
        assert!(matches!(sent.recv().await, Some(ClientMessage::ConfirmScreenSubscription {
            target_peer_id: 5, attempt_id: 1, epoch: 4, ..
        })));
        assert_eq!(state.viewing_peer.load(Ordering::SeqCst), 5);
        assert!(!watch.is_finished());

        let mut header = MediaHeader::new_video_key(1, 5, 0, 1000, 1, false);
        header.flags |= 3 << 2;
        let mut receiver = state.screen_viewer.lock().await;
        let now = std::time::Instant::now();
        assert!(receiver.on_keyframe(&header, bytes::Bytes::from_static(&[1]), now).is_empty());
        header.flags = 4 << 2;
        assert_eq!(receiver.on_keyframe(&header, bytes::Bytes::from_static(&[2]), now).len(), 1);
        drop(receiver);

        confirm_watched_share(&state, 1, 5, true).await;
        assert!(watch.await.unwrap().is_ok());
    }

    #[tokio::test]
    async fn asking_who_shares_does_not_touch_the_watched_share() {
        let state = AppState::new();
        let (control, mut sent) = mpsc::channel(8);
        *state.control_tx.write().await = Some(control);
        let peers = vec![(Uuid::new_v4(), 5), (Uuid::new_v4(), 6)];
        probe_shares(&state, peers.clone()).await.unwrap();
        assert!(sent.try_recv().is_err(), "an old server cannot answer");
        state.screen_peer_supported.store(true, Ordering::SeqCst);
        probe_shares(&state, peers).await.unwrap();
        for peer in [5, 6] {
            assert!(matches!(sent.recv().await, Some(ClientMessage::SubscribeScreenPeer { target_peer_id, attempt_id, .. })
                if target_peer_id == peer && attempt_id >= PROBE_ATTEMPT));
        }
        assert!(state.screen_watch.lock().await.current.is_none());
        assert_eq!(state.screen_watch.lock().await.last_attempt, 0);
    }

    #[tokio::test]
    async fn stopping_a_share_invalidates_the_pending_confirmation() {
        let state = AppState::new();
        let (control, mut sent) = mpsc::channel(8);
        *state.control_tx.write().await = Some(control);
        state.screen_peer_supported.store(true, Ordering::SeqCst);
        let user = Uuid::new_v4();
        let viewer = state.clone();
        let watch = tokio::spawn(async move {
            watch_screen(&viewer, user, 5, 1, Some(0), Channel::new(|_| Ok(()))).await
        });
        assert!(matches!(sent.recv().await, Some(ClientMessage::SubscribeScreenPeer { .. })));
        prepare_watched_share(&state, 1, 5, Some(4)).await;
        assert!(matches!(sent.recv().await, Some(ClientMessage::ConfirmScreenSubscription { .. })));
        state.stop_watching_peer(5).await;
        confirm_watched_share(&state, 1, 5, true).await;

        assert!(watch.await.unwrap().is_err());
        assert_eq!(state.viewing_peer.load(Ordering::SeqCst), 0);
        assert!(state.video_channel.read().await.is_none());
    }

    #[tokio::test]
    async fn a_delayed_command_from_a_cancelled_attempt_or_prior_session_cannot_subscribe() {
        let state = AppState::new();
        let (control, mut sent) = mpsc::channel(8);
        *state.control_tx.write().await = Some(control);
        state.screen_peer_supported.store(true, Ordering::SeqCst);
        let user = Uuid::new_v4();
        unsubscribe_watched_share(&state, user, 5, 1).await.unwrap();
        assert!(watch_screen(&state, user, 5, 1, Some(0), Channel::new(|_| Ok(()))).await.is_err());
        state.session_generation.store(1, Ordering::SeqCst);
        assert!(watch_screen(&state, user, 5, 2, Some(0), Channel::new(|_| Ok(()))).await.is_err());
        assert!(sent.try_recv().is_err());
    }
}

static THUMBNAILS: std::sync::OnceLock<std::sync::Mutex<ThumbnailCache>> = std::sync::OnceLock::new();

/// A JPEG preview (about `max_width` px wide) of a monitor (`kind` = "monitor") or a window
/// (`kind` = "window"), for the share picker. Repeated calls within a fraction of a second
/// are answered from a cache.
#[tauri::command]
pub async fn capture_thumbnail(kind: String, id: u32, max_width: Option<u32>) -> Result<tauri::ipc::Response, String> {
    let window = match kind.as_str() {
        "monitor" => false,
        "window" => true,
        other => return Err(format!("Unknown source kind \"{other}\"")),
    };
    let width = max_width.unwrap_or(320);
    let bytes = tokio::task::spawn_blocking(move || {
        let cache = THUMBNAILS.get_or_init(|| std::sync::Mutex::new(ThumbnailCache::new()));
        let key = (window, id, width);
        let recent = cache.lock().map_err(|_| "preview cache is poisoned".to_string())?.recent(key, std::time::Instant::now());
        if let Some(bytes) = recent { return Ok::<_, String>(bytes); }
        // Outside the lock: a program that hangs delays its own preview only.
        let frame = if window { capture_window(id) } else { capture_monitor(id as usize) }
            .map_err(|e| format!("Could not capture the preview: {e}"))?;
        let bytes = thumbnail_jpeg(&frame, width)?;
        cache.lock().map_err(|_| "preview cache is poisoned".to_string())?.store(key, std::time::Instant::now(), &bytes);
        Ok(bytes)
    })
    .await
    .map_err(|e| e.to_string())??;
    Ok(tauri::ipc::Response::new(bytes))
}

#[cfg(test)]
mod share_fps_tests {
    use super::*;

    #[test]
    fn only_supported_bitrate_presets_override_automatic_selection() {
        assert_eq!(share_bitrate(None), None);
        assert_eq!(share_bitrate(Some(2_000)), Some(2_000_000));
        for rate in [4_000, 6_000, 8_000, 10_000, 12_000] {
            assert_eq!(share_bitrate(Some(rate)), Some(rate * 1_000));
        }
        assert_eq!(share_bitrate(Some(7_000)), None);
        assert_eq!(share_bitrate(Some(u32::MAX)), None);
    }

    #[test]
    fn share_fps_table() {
        for (requested, expected) in [(None, 30), (Some(30), 30), (Some(60), 60), (Some(0), 30), (Some(120), 30)] {
            assert_eq!(share_fps(requested), expected, "requested {requested:?}");
        }
    }

    #[test]
    fn round1_keeps_one_decimal() {
        assert_eq!(round1(58.44), 58.4);
        assert_eq!(round1(29.96), 30.0);
    }
}

#[cfg(test)]
mod minimized_window_tests {
    use super::*;
    use finch_screen::PixelFormat;

    /// A capture session that answers its first picture with a fixed outcome.
    struct FakePicture(Option<FirstFrame>);

    impl FrameSource for FakePicture {
        fn next_frame(&mut self) -> Result<finch_screen::RawFrame, String> {
            Err("no picture".to_string())
        }
    }

    impl PictureSession for FakePicture {
        fn first_frame(&mut self, _wait: Duration) -> FirstFrame {
            self.0.take().unwrap_or(FirstFrame::NotYet)
        }
    }

    fn window(title: &str, width: u32, height: u32, is_minimized: bool) -> WindowInfo {
        WindowInfo { id: 9, title: title.into(), app_name: "game.exe".into(), width, height, is_minimized, is_maximized: false }
    }

    #[test]
    fn list_keeps_minimized_windows() {
        assert!(shareable(&window("Rocket League", 0, 0, true)));
        assert!(!shareable(&window("Rocket League", 0, 0, false)));
        assert!(!shareable(&window("", 1920, 1080, false)));
        assert!(!shareable(&window("", 0, 0, true)));
    }

    #[test]
    fn a_minimized_window_starts_without_a_first_frame() {
        let restored = start_picture_session(FakePicture(Some(FirstFrame::NotYet)), true, 9, |_| Some((800, 600)), || Some((1920, 1080)));
        assert!(matches!(restored, Some((_, 800, 600))));
        let primary = start_picture_session(FakePicture(Some(FirstFrame::NotYet)), true, 9, |_| None, || Some((1920, 1080)));
        assert!(matches!(primary, Some((_, 1920, 1080))));
    }

    #[test]
    fn a_screen_without_a_picture_or_a_closed_window_uses_snapshots() {
        assert!(start_picture_session(FakePicture(Some(FirstFrame::NotYet)), false, 1, |_| Some((800, 600)), || None).is_none());
        assert!(start_picture_session(FakePicture(Some(FirstFrame::Closed)), true, 9, |_| Some((800, 600)), || None).is_none());
    }

    #[test]
    fn a_first_picture_gives_its_size() {
        let frame = finch_screen::RawFrame::new(64, 48, PixelFormat::Bgra, bytes::Bytes::from(vec![0; 64 * 48 * 4]));
        assert!(matches!(start_picture_session(FakePicture(Some(FirstFrame::Frame(frame))), true, 9, |_| None, || None), Some((_, 64, 48))));
    }
}

#[cfg(test)]
mod audio_scope_tests {
    use super::*;
    #[tokio::test]
    async fn cancel_attempt_blocks_delayed_start_and_spares_next_sender() {
        let state = AppState::new();
        cancel_attempt(&state, 1).await.unwrap();
        assert!(state.reserve_screen_attempt(1).is_err());
        let old = state.reserve_screen_attempt(2).unwrap();
        cancel_attempt(&state, 2).await.unwrap();
        assert!(state.with_screen_share(old.generation(), || Ok(())).is_err());
        let current = state.reserve_screen_attempt(3).unwrap().commit();
        drop(old);
        cancel_attempt(&state, 2).await.unwrap();
        assert!(state.with_screen_share(current, || Ok(())).is_ok());
        cancel_attempt(&state, 3).await.unwrap();
        assert!(state.with_screen_share(current, || Ok(())).is_err());
    }
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn stop_during_first_frame_prevents_start_announcement() {
        let state = AppState::new();
        *state.current_voice_channel.write().await = Some(7);
        let (tx, mut rx) = tokio::sync::mpsc::channel(8);
        let (entered_tx, entered_rx) = tokio::sync::oneshot::channel();
        let (resume_tx, resume_rx) = tokio::sync::oneshot::channel();
        let worker_state = state.clone();
        let worker = tokio::spawn(async move {
            let (reservation, ()) = prepare_screen_share(&worker_state, 1, |_| async move {
                let _ = entered_tx.send(());
                resume_rx.await.map_err(|e| e.to_string())?;
                Ok(())
            }).await?;
            announce_screen_share(&worker_state, reservation.generation(), 7, 0, &tx,
                ClientMessage::StartScreenShare { epoch: 0, codec: VideoCodec::H264, width: 640, height: 480, fps: 30 }, || Ok(())).await
        });
        entered_rx.await.unwrap();
        let was_active = state.stop_screen_share();
        resume_tx.send(()).unwrap();
        let result = worker.await.unwrap();
        assert!(was_active);
        assert_eq!(result, Err("screen-share-ended-before-start".to_string()));
        assert!(rx.try_recv().is_err(), "a canceled preflight must not announce a new share");
        assert!(state.begin_screen_share().is_ok());
        state.stop_screen_share();
    }

    #[tokio::test]
    async fn failed_first_frame_releases_the_start_reservation() {
        let state = AppState::new();
        let result = prepare_screen_share(&state, 1, |_| async { Err::<(), _>("capture failed".to_string()) }).await;
        assert!(matches!(result, Err(ref reason) if reason == "capture failed"));
        assert!(state.begin_screen_share().is_ok());
        state.stop_screen_share();
    }

    struct WaitingFrame {
        entered: Option<tokio::sync::oneshot::Sender<()>>,
        resume: std::sync::mpsc::Receiver<()>,
    }
    impl FrameSource for WaitingFrame {
        fn next_frame(&mut self) -> Result<finch_screen::RawFrame, String> {
            if let Some(entered) = self.entered.take() {
                let _ = entered.send(());
                self.resume.recv().map_err(|e| e.to_string())?;
            }
            Ok(finch_screen::RawFrame::new(64, 64, finch_screen::PixelFormat::Bgra, bytes::Bytes::from(vec![90; 64 * 64 * 4])))
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn stop_publishes_control_and_end_before_next_start() -> anyhow::Result<()> {
        let server = finch_testbed::server::TestServer::start().await?;
        let client = finch_testbed::client::TestClient::register(&server, "stopjoinrace").await?;
        let state = AppState::new();
        *state.current_voice_channel.write().await = Some(7);
        let old = state.begin_screen_share().unwrap();
        let (tx, mut rx) = tokio::sync::mpsc::channel(8);
        *state.control_tx.write().await = Some(tx.clone());
        let (entered_tx, entered_rx) = tokio::sync::oneshot::channel();
        let (resume_tx, resume_rx) = std::sync::mpsc::channel();
        let sharer = ScreenSharer::start(client.session.connection.clone(), tokio::runtime::Handle::current(),
            7, client.session.session_peer_id, ShareConfig::default(),
            Box::new(WaitingFrame { entered: Some(entered_tx), resume: resume_rx }), |_| {});
        *state.screen_sharer.lock().unwrap() = Some(sharer);
        entered_rx.await.unwrap();
        let stopping_state = state.clone();
        let end_published = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let stopped_event = end_published.clone();
        let stopping = tokio::spawn(async move {
            finish_screen_share(&stopping_state, Some(old), move |ended| {
                assert_eq!(ended, old);
                stopped_event.store(true, Ordering::SeqCst);
            }).await
        });
        tokio::time::timeout(std::time::Duration::from_secs(2), async {
            while state.screen_share_generation().unwrap() == old { tokio::task::yield_now().await; }
        }).await?;
        let new = state.begin_screen_share().unwrap();
        let starting_state = state.clone();
        let starting = tokio::spawn(async move {
            announce_screen_share(&starting_state, new, 7, 0, &tx,
                ClientMessage::StartScreenShare { epoch: 0, codec: VideoCodec::H264, width: 640, height: 480, fps: 30 }, || {
                    assert!(end_published.load(Ordering::SeqCst), "publish the old end before installing new video");
                    Ok(())
                }).await
        });
        let premature = tokio::time::timeout(std::time::Duration::from_millis(50), rx.recv()).await;
        // Release the real capture thread even when a regression makes Start arrive too early.
        resume_tx.send(()).unwrap();
        assert!(stopping.await?);
        assert!(starting.await?.is_ok());
        assert!(premature.is_err(), "a new Start must wait while old workers are being joined");
        assert!(matches!(rx.recv().await, Some(ClientMessage::StopScreenShare)));
        assert!(matches!(rx.recv().await, Some(ClientMessage::StartScreenShare { .. })));
        state.stop_screen_share();
        Ok(())
    }

    #[tokio::test]
    async fn dropped_preflight_cancels_its_reservation() {
        let state = AppState::new();
        let worker_state = state.clone();
        let (entered_tx, entered_rx) = tokio::sync::oneshot::channel();
        let worker = tokio::spawn(async move {
            prepare_screen_share(&worker_state, 1, |_| async move {
                let _ = entered_tx.send(());
                std::future::pending::<Result<(), String>>().await
            }).await.is_ok()
        });
        entered_rx.await.unwrap();
        worker.abort();
        assert!(worker.await.unwrap_err().is_cancelled());
        assert!(state.begin_screen_share().is_ok());
        state.stop_screen_share();
    }

    #[tokio::test]
    async fn a_frame_from_another_room_or_session_cannot_be_announced() {
        let state = AppState::new();
        *state.current_voice_channel.write().await = Some(7);
        let (tx, mut rx) = tokio::sync::mpsc::channel(8);
        for (channel, session_generation) in [(8, 0), (7, 1)] {
            let reservation = state.reserve_screen_share().unwrap();
            *state.current_voice_channel.write().await = Some(channel);
            state.session_generation.store(session_generation, Ordering::SeqCst);
            let result = announce_screen_share(&state, reservation.generation(), 7, 0, &tx,
                ClientMessage::StartScreenShare { epoch: 0, codec: VideoCodec::H264, width: 640, height: 480, fps: 30 }, || panic!("stale frame must not install video")).await;
            assert_eq!(result, Err("screen-share-ended-before-start".to_string()));
            assert!(rx.try_recv().is_err());
        }
    }

    /// Without an end to a room change the stop could only wait, still sending.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn stop_ends_the_media_while_a_room_change_is_pending() -> anyhow::Result<()> {
        struct Moving(u8);
        impl FrameSource for Moving {
            fn next_frame(&mut self) -> Result<finch_screen::RawFrame, String> {
                std::thread::sleep(Duration::from_millis(16));
                self.0 = self.0.wrapping_add(9);
                Ok(finch_screen::RawFrame::new(64, 64, finch_screen::PixelFormat::Bgra, bytes::Bytes::from(vec![self.0; 64 * 64 * 4])))
            }
        }
        let server = finch_testbed::server::TestServer::start().await?;
        let client = finch_testbed::client::TestClient::register(&server, "stoppending").await?;
        let state = AppState::new();
        let generation = state.begin_screen_share().unwrap();
        let sharer = ScreenSharer::start(client.session.connection.clone(), tokio::runtime::Handle::current(),
            7, client.session.session_peer_id, ShareConfig::default(), Box::new(Moving(0)), |_| {});
        *state.screen_sharer.lock().unwrap() = Some(sharer);
        let sent = || { let stats = client.session.connection.stats().frame_tx; stats.datagram + stats.stream };
        tokio::time::sleep(Duration::from_millis(400)).await;
        assert!(sent() > 5);

        let transition = state.voice_transition.lock().await;
        let stopping_state = state.clone();
        let stopping = tokio::spawn(async move { finish_screen_share(&stopping_state, None, |_| {}).await });
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(!stopping.is_finished(), "the orderly end still waits for the room");
        let quiet = sent();
        tokio::time::sleep(Duration::from_millis(400)).await;
        assert!(sent() <= quiet + 1, "new media after stop");
        drop(transition);
        assert!(stopping.await?);
        assert!(state.with_screen_share(generation, || Ok(())).is_err());
        Ok(())
    }

    #[tokio::test]
    async fn a_refused_share_ends_whenever_the_refusal_arrives() {
        assert!(is_share_refusal(429, "Wait 9 s; too many screen shares"));
        assert!(!is_share_refusal(429, "Wait 9 s; too many room joins"));
        assert!(!is_share_refusal(400, "too many screen shares"));
        let state = AppState::new();
        let reservation = state.reserve_screen_attempt(1).unwrap();
        let ended = std::cell::Cell::new(None);
        end_refused_share(&state, |generation| ended.set(Some(generation))).await;
        assert_eq!(ended.get(), Some(reservation.generation()));
        assert!(state.with_screen_share(reservation.generation(), || Ok(())).is_err(), "start must not finish afterwards");
        ended.set(None);
        end_refused_share(&state, |generation| ended.set(Some(generation))).await;
        assert_eq!(ended.get(), None);
    }

    #[test]
    fn a_reused_window_handle_is_not_shared() {
        assert!(still_owned(Some(7), Some(8)).is_err());
        for (expected, actual) in [(Some(7), Some(7)), (None, Some(8)), (Some(7), None)] {
            assert!(still_owned(expected, actual).is_ok());
        }
    }

    #[test]
    fn sound_failures_name_their_cause() {
        assert_eq!(audio_failure(&AudioSourceKind::AllExceptSelf, "HRESULT".into()), "sound-exclusion-unavailable");
        assert_eq!(audio_failure(&AudioSourceKind::OnlyProcess(7), "HRESULT".into()), "HRESULT");
    }

    #[test]
    fn fs_048_windows_sharing_a_pid_have_the_same_audio_source() {
        let windows = [(10, 7), (11, 7), (12, 8)];
        let audio = |id| {
            let pid = windows.iter().find(|(window, _)| *window == id).map(|(_, pid)| *pid);
            requested_audio_source(Some("window"), "window", pid)
        };
        assert_eq!(audio(10), Ok(AudioSourceKind::OnlyProcess(7)));
        assert_eq!(audio(10), audio(11));
        assert_ne!(audio(10), audio(12));
    }

    #[test]
    fn missing_window_pid_disables_audio_instead_of_sharing_the_computer() {
        assert_eq!(requested_audio_source(Some("window"), "window", None), Err("window-audio-unavailable".to_string()));
        assert_eq!(requested_audio_source(Some("window"), "window", Some(7)), Ok(AudioSourceKind::OnlyProcess(7)));
    }
    #[test]
    fn scope_to_source_table() {
        for (scope, kind, pid, expected) in [
            (Some("window"), "window", Some(7), AudioSourceKind::OnlyProcess(7)),
            (Some("window"), "window", None, AudioSourceKind::AllExceptSelf),
            (Some("window"), "monitor", Some(7), AudioSourceKind::AllExceptSelf),
            (None, "window", Some(7), AudioSourceKind::AllExceptSelf),
            (Some("system"), "window", Some(7), AudioSourceKind::AllExceptSelf),
            (Some("invalid"), "window", Some(7), AudioSourceKind::AllExceptSelf),
            (Some("device"), "monitor", None, AudioSourceKind::Device),
            (Some("device"), "window", Some(7), AudioSourceKind::Device),
        ] {
            assert_eq!(scope_to_source(scope, kind, pid), expected);
        }
    }
}
