//! Windows Graphics Capture (WGC) sessions.
//!
//! A [`WgcCapture`] keeps a capture session open on a background thread. Each
//! frame the OS delivers is copied (without row padding) into a single slot
//! that keeps only the newest frame, so a slow consumer drops frames instead of
//! queueing them.

use std::error::Error as StdError;
use std::ffi::c_void;
use std::fmt::Display;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread;
use std::time::{Duration, Instant};

use bytes::Bytes;
use windows::Win32::Graphics::Direct3D11::ID3D11Texture2D;
use windows::core::Interface;
use windows_capture::capture::{CaptureControl, Context, GraphicsCaptureApiHandler};
use windows_capture::frame::Frame;
use windows_capture::graphics_capture_api::{GraphicsCaptureApi, InternalCaptureControl};
use windows_capture::monitor::Monitor;
use windows_capture::settings::{
    ColorFormat, CursorCaptureSettings, DirtyRegionSettings, DrawBorderSettings,
    MinimumUpdateIntervalSettings, SecondaryWindowSettings, Settings,
};
use windows_capture::window::Window;

use crate::capture::{PixelFormat, RawFrame, ScreenCaptureError};
use crate::readback::Readback;

/// What to capture.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WgcTarget {
    /// Monitor id as returned by `capture::list_monitors()` (`MonitorInfo::id`).
    Monitor(u32),
    /// Window id as returned by `capture::list_windows()` (`WindowInfo::id`, the HWND).
    Window(u32),
}

type HandlerError = Box<dyn StdError + Send + Sync>;
type Control = CaptureControl<FrameHandler, HandlerError>;

/// State shared between the capture thread and the consumer.
struct Shared {
    slot: Mutex<Option<RawFrame>>,
    ready: Condvar,
    closed: AtomicBool,
    limit: std::sync::atomic::AtomicU8,
}

impl Shared {
    fn new() -> Self {
        Self {
            slot: Mutex::new(None),
            ready: Condvar::new(),
            closed: AtomicBool::new(false),
            limit: std::sync::atomic::AtomicU8::new(0),
        }
    }

    fn mark_closed(&self) {
        self.closed.store(true, Ordering::SeqCst);
        self.ready.notify_all();
    }
}

/// Locks the slot, marking the session closed if the lock is poisoned.
fn lock_slot(shared: &Shared) -> Option<MutexGuard<'_, Option<RawFrame>>> {
    match shared.slot.lock() {
        Ok(guard) => Some(guard),
        Err(_) => {
            tracing::warn!("WGC frame slot lock is poisoned; closing capture session");
            shared.mark_closed();
            None
        }
    }
}

/// Handler run by `windows-capture` on its capture thread.
struct FrameHandler {
    shared: Arc<Shared>,
    copy_interval: Option<Duration>,
    next_copy: Option<Instant>,
    readback: Readback,
}

/// The texture of a frame. `windows-capture` uses another version of the `windows` crate, but both
/// wrap the same COM pointer. Its own CPU copy is avoided: it reads memory of a texture that has
/// already been released, and cannot follow a window that grows beyond 4K.
fn frame_texture(frame: &Frame) -> Option<ID3D11Texture2D> {
    // SAFETY: the wrapper is a transparent, non-null interface pointer that stays valid while the
    // frame is borrowed; cloning the borrowed interface takes a reference of its own.
    unsafe {
        let raw: *mut c_void = std::mem::transmute_copy(frame.as_raw_texture());
        ID3D11Texture2D::from_raw_borrowed(&raw).cloned()
    }
}

struct CaptureFlags {
    shared: Arc<Shared>,
    copy_interval: Option<Duration>,
}

impl GraphicsCaptureApiHandler for FrameHandler {
    type Flags = CaptureFlags;
    type Error = HandlerError;

    fn new(ctx: Context<Self::Flags>) -> Result<Self, Self::Error> {
        Ok(Self { shared: ctx.flags.shared, copy_interval: ctx.flags.copy_interval, next_copy: None, readback: Readback::default() })
    }

    fn on_frame_arrived(
        &mut self,
        frame: &mut Frame,
        capture_control: InternalCaptureControl,
    ) -> Result<(), Self::Error> {
        let limit = self.shared.limit.load(Ordering::Relaxed);
        if let Some(interval) = (limit > 0).then(|| min_update_interval(limit)).or(self.copy_interval) {
            let Some(next) = next_copy_at(self.next_copy, Instant::now(), interval) else { return Ok(()) };
            self.next_copy = Some(next);
        }
        let texture = frame_texture(frame).ok_or("WGC frame without a texture")?;
        // SAFETY: plain queries of a live texture and its device.
        let context = unsafe { texture.GetDevice()?.GetImmediateContext()? };
        let copied = self.readback.copy(&context, &texture)?;
        let (width, height) = (copied.width, copied.height);
        let data = Bytes::from(copied.read()?);

        match lock_slot(&self.shared) {
            Some(mut slot) => {
                *slot = Some(RawFrame::new(width, height, PixelFormat::Bgra, data));
                self.shared.ready.notify_one();
            }
            None => capture_control.stop(),
        }
        Ok(())
    }

    fn on_closed(&mut self) -> Result<(), Self::Error> {
        tracing::debug!("WGC capture item closed");
        self.shared.mark_closed();
        Ok(())
    }
}

/// A running Windows Graphics Capture session. Frames arrive on a background thread; the newest one waits in a slot.
pub struct WgcCapture {
    shared: Arc<Shared>,
    control: Option<Control>,
}

/// The shortest time between two frames the OS delivers for a share at `max_fps`.
///
/// Without this limit WGC delivers a frame for every refresh of the monitor (180 per second on a
/// 180 Hz display), and each one costs a GPU read-back and a copy. `0` counts as 30.
pub fn min_update_interval(max_fps: u8) -> Duration {
    let fps = if max_fps == 0 { 30 } else { max_fps };
    Duration::from_micros(1_000_000 / u64::from(fps))
}

fn update_intervals(fps: u8, os_supports_interval: bool) -> (MinimumUpdateIntervalSettings, Option<Duration>) {
    let interval = min_update_interval(fps);
    if os_supports_interval {
        (MinimumUpdateIntervalSettings::Custom(interval), None)
    } else {
        (MinimumUpdateIntervalSettings::Default, Some(interval))
    }
}

fn next_copy_at(previous: Option<Instant>, now: Instant, interval: Duration) -> Option<Instant> {
    let due = previous.unwrap_or(now);
    if now < due {
        return None;
    }
    let next = due + interval;
    Some(if next > now { next } else { now + interval })
}

impl WgcCapture {
    /// Apply a lower rate before GPU readback, including on Windows builds with OS pacing.
    pub fn limit_fps(&self, fps: u8) {
        self.shared.limit.store(fps, Ordering::Relaxed);
    }
    /// Start capturing at most `max_fps` frames per second. Errors (unsupported Windows, target not found, session refused) are returned, never panicked.
    pub fn start(target: WgcTarget, max_fps: u8) -> Result<Self, ScreenCaptureError> {
        let shared = Arc::new(Shared::new());
        // Older versions support capture but reject a custom MinUpdateInterval.
        // Pace copies ourselves there, before the GPU read-back.
        let intervals = update_intervals(max_fps, GraphicsCaptureApi::is_minimum_update_interval_supported().unwrap_or(false));

        let control = match target {
            WgcTarget::Monitor(id) => {
                let handle = find_monitor_handle(id)?;
                start_with_retries(|border, cursor| {
                    let monitor = Monitor::from_raw_hmonitor(handle);
                    FrameHandler::start_free_threaded(settings(monitor, border, cursor, shared.clone(), intervals))
                })?
            }
            WgcTarget::Window(id) => {
                let handle = find_window_handle(id)?;
                start_with_retries(|border, cursor| {
                    let window = Window::from_raw_hwnd(handle);
                    FrameHandler::start_free_threaded(settings(window, border, cursor, shared.clone(), intervals))
                })?
            }
        };

        Ok(Self {
            shared,
            control: Some(control),
        })
    }

    /// Wait up to `timeout` for a frame newer than the last one taken. `None` = nothing new (a still screen sends no frames).
    pub fn take_frame(&self, timeout: Duration) -> Option<RawFrame> {
        let deadline = Instant::now() + timeout;
        let mut slot = lock_slot(&self.shared)?;
        loop {
            if let Some(frame) = slot.take() {
                return Some(frame);
            }
            if self.shared.closed.load(Ordering::SeqCst) {
                return None;
            }
            let now = Instant::now();
            if now >= deadline {
                return None;
            }
            slot = match self.shared.ready.wait_timeout(slot, deadline - now) {
                Ok((guard, _)) => guard,
                Err(_) => {
                    tracing::warn!("WGC frame slot wait failed; closing capture session");
                    self.shared.mark_closed();
                    return None;
                }
            };
        }
    }

    /// True once the session ended by itself (window closed, display gone) or failed.
    pub fn is_closed(&self) -> bool {
        if self.shared.closed.load(Ordering::SeqCst) {
            return true;
        }
        match &self.control {
            Some(control) => control.is_finished(),
            None => true,
        }
    }
}

impl Drop for WgcCapture {
    fn drop(&mut self) {
        self.shared.mark_closed();
        if let Some(control) = self.control.take() {
            // `stop` posts WM_QUIT and joins the capture thread. Run it detached
            // so dropping a session never blocks the caller.
            let spawned = thread::Builder::new()
                .name("finch-wgc-stop".to_string())
                .spawn(move || {
                    if let Err(e) = control.stop() {
                        tracing::warn!(error = %e, "WGC session stopped with an error");
                    }
                });
            if let Err(e) = spawned {
                tracing::warn!(error = %e, "Could not spawn WGC stop thread");
            }
        }
    }
}

fn settings<T>(
    item: T,
    border: DrawBorderSettings,
    cursor: CursorCaptureSettings,
    shared: Arc<Shared>,
    intervals: (MinimumUpdateIntervalSettings, Option<Duration>),
) -> Settings<CaptureFlags, T>
where
    T: windows_capture::settings::TryIntoCaptureItemWithType,
{
    Settings::new(
        item,
        cursor,
        border,
        SecondaryWindowSettings::Default,
        intervals.0,
        DirtyRegionSettings::Default,
        ColorFormat::Bgra8,
        CaptureFlags { shared, copy_interval: intervals.1 },
    )
}

/// Starts a session without the yellow border and with the pointer. Older versions of Windows refuse
/// to change either, so both fall back to the default, one at a time: it draws the pointer, too.
fn start_with_retries<T, E, F>(mut attempt: F) -> Result<T, ScreenCaptureError>
where
    E: Display,
    F: FnMut(DrawBorderSettings, CursorCaptureSettings) -> Result<T, E>,
{
    let mut last = None;
    for (border, cursor) in [
        (DrawBorderSettings::WithoutBorder, CursorCaptureSettings::WithCursor),
        (DrawBorderSettings::Default, CursorCaptureSettings::WithCursor),
        (DrawBorderSettings::Default, CursorCaptureSettings::Default),
    ] {
        match attempt(border, cursor) {
            Ok(control) => return Ok(control),
            Err(e) => {
                tracing::warn!(error = %e, ?border, ?cursor, "WGC refused a session with these settings");
                last = Some(e.to_string());
            }
        }
    }
    Err(ScreenCaptureError::XCap(xcap::XCapError::new(format!(
        "Windows Graphics Capture session could not be started: {}", last.unwrap_or_default()
    ))))
}

/// Maps a monitor id from `xcap` (`HMONITOR` truncated to u32, see xcap `impl_monitor.rs`) back to its handle.
fn find_monitor_handle(id: u32) -> Result<*mut c_void, ScreenCaptureError> {
    let monitors = Monitor::enumerate().map_err(|e| {
        tracing::warn!(error = %e, "WGC monitor enumeration failed");
        ScreenCaptureError::NoMonitorsAvailable
    })?;
    if monitors.is_empty() {
        return Err(ScreenCaptureError::NoMonitorsAvailable);
    }
    monitors
        .iter()
        .map(Monitor::as_raw_hmonitor)
        .find(|&handle| handle as usize as u32 == id)
        .ok_or_else(|| {
            tracing::warn!(id, "No monitor matches the WGC monitor id");
            ScreenCaptureError::MonitorNotFound(id as usize)
        })
}

/// Maps a window id from `xcap` (`HWND` truncated to u32, see xcap `impl_window.rs`) back to its handle.
fn find_window_handle(id: u32) -> Result<*mut c_void, ScreenCaptureError> {
    let windows = Window::enumerate().map_err(|e| {
        tracing::warn!(error = %e, "WGC window enumeration failed");
        ScreenCaptureError::NoWindowsAvailable
    })?;
    if windows.is_empty() {
        return Err(ScreenCaptureError::NoWindowsAvailable);
    }
    windows
        .iter()
        .map(Window::as_raw_hwnd)
        .find(|&handle| handle as usize as u32 == id)
        .ok_or_else(|| {
            tracing::warn!(id, "No window matches the WGC window id");
            ScreenCaptureError::WindowNotFound(id)
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn min_update_interval_follows_the_share_fps() {
        assert_eq!(min_update_interval(30), Duration::from_micros(33_333));
        assert_eq!(min_update_interval(60), Duration::from_micros(16_666));
        assert_eq!(min_update_interval(0), Duration::from_micros(33_333));
    }

    #[test]
    fn older_windows_keeps_wgc_with_software_pacing() {
        let interval = Duration::from_micros(16_666);
        assert_eq!(update_intervals(60, true), (MinimumUpdateIntervalSettings::Custom(interval), None));
        assert_eq!(update_intervals(60, false), (MinimumUpdateIntervalSettings::Default, Some(interval)));
    }

    #[test]
    fn software_pacing_keeps_its_cadence_after_a_late_callback() {
        let interval = Duration::from_millis(16);
        let first = Instant::now();
        let second = first + interval;
        assert_eq!(next_copy_at(None, first, interval), Some(second));
        assert_eq!(next_copy_at(Some(second), first + Duration::from_millis(10), interval), None);
        assert_eq!(next_copy_at(Some(second), first + Duration::from_millis(19), interval), Some(second + interval));
        let resumed = first + Duration::from_secs(2);
        assert_eq!(next_copy_at(Some(second), resumed, interval), Some(resumed + interval));
    }

    #[test]
    fn a_refused_pointer_setting_does_not_cost_the_session() {
        let mut tried = Vec::new();
        let started = start_with_retries(|border, cursor| {
            tried.push((border, cursor));
            if cursor == CursorCaptureSettings::Default { Ok(7) } else { Err("not supported") }
        });
        assert_eq!(started.unwrap(), 7);
        assert_eq!(tried.len(), 3);
        assert!(start_with_retries(|_, _| Err::<(), _>("refused")).is_err());
    }

    #[test]
    fn start_unknown_monitor_is_error() {
        assert!(WgcCapture::start(WgcTarget::Monitor(u32::MAX), 60).is_err());
    }

    #[test]
    fn start_unknown_window_is_error() {
        assert!(WgcCapture::start(WgcTarget::Window(u32::MAX), 60).is_err());
    }

    #[test]
    fn take_frame_on_primary_returns_well_formed_frame_or_none() {
        let Ok(monitors) = crate::capture::list_monitors() else {
            return;
        };
        let Some(primary) = monitors.iter().find(|m| m.is_primary) else {
            return;
        };
        // Headless machines cannot start a session; that is not a failure here.
        let Ok(capture) = WgcCapture::start(WgcTarget::Monitor(primary.id), 60) else {
            return;
        };
        if let Some(frame) = capture.take_frame(Duration::from_millis(500)) {
            assert_eq!(frame.data.len(), (frame.width * frame.height * 4) as usize);
            assert_eq!(frame.format, PixelFormat::Bgra);
        }
    }
}
