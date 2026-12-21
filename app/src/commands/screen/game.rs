//! Explicit display sharing tied to a foreground game. This is never used as
//! an automatic fallback for a window-only share.
use super::{owner, window_restore_size};
use finch_client_core::screen::{FramePoll, FrameSource};
use finch_screen::{DesktopDuplication, RawFrame};
use std::time::{Duration, Instant};
use windows_sys::Win32::{
    Foundation::{POINT, RECT},
    Graphics::Gdi::{
        ClientToScreen, GetMonitorInfoW, MONITOR_DEFAULTTONULL, MONITORINFO, MonitorFromWindow,
    },
    UI::WindowsAndMessaging::{
        GWL_STYLE, GetClientRect, GetForegroundWindow, GetWindowLongW, IsIconic, IsWindowVisible,
        WS_CAPTION,
    },
};

fn game_bounds(x: i32, y: i32, w: i32, h: i32, mw: i32, mh: i32, borderless: bool) -> bool {
    if w <= 0 || h <= 0 || mw <= 0 || mh <= 0 {
        return false;
    }
    if x <= 0 && y <= 0 && x.saturating_add(w) >= mw && y.saturating_add(h) >= mh {
        return true;
    }
    // With GPU scaling the swap chain can still report a 4:3 render size
    // while Windows reports the display's native (usually wider) mode.
    let aligned = |offset: i32, size: i32, span: i32| {
        offset.abs_diff(0) <= 2 || offset.abs_diff((span - size) / 2) <= 2
    };
    borderless
        && (i64::from(w) * 3 - i64::from(h) * 4).abs() <= 4
        && aligned(x, w, mw)
        && aligned(y, h, mh)
}

fn same_game_output(display: u32, after: Option<u32>) -> bool {
    after == Some(display)
}

struct GameCapture {
    id: u32,
    pid: u32,
    session: Option<(u32, DesktopDuplication)>,
    changed: bool,
    next: Instant,
    interval: Duration,
    failures: u8,
}

pub(super) fn open(id: u32, fps: u8) -> Result<(Box<dyn FrameSource>, u32, u32), String> {
    let pid = owner(id).ok_or("The selected game closed")?;
    // The picker still owns focus. Only read placement until the player
    // returns to the game. The actual frame dimensions drive the encoder.
    let (w, h) = window_restore_size(id).ok_or("The game window has no size")?;
    let capture = GameCapture {
        id,
        pid,
        session: None,
        changed: false,
        next: Instant::now(),
        interval: Duration::from_secs_f64(1.0 / f64::from(fps.max(1))),
        failures: 0,
    };
    Ok((Box::new(capture), w, h))
}

impl GameCapture {
    fn target(&self) -> Result<Option<u32>, String> {
        if owner(self.id) != Some(self.pid) {
            return Err("The selected game closed".into());
        }
        // SAFETY: only query OS-owned handles. Win32 writes to stack buffers
        // that are read on success. No input, focus or cursor state is set.
        unsafe {
            let window = GetForegroundWindow();
            if window.is_null()
                || window as usize as u32 != self.id
                || IsIconic(window) != 0
                || IsWindowVisible(window) == 0
            {
                return Ok(None);
            }
            let monitor = MonitorFromWindow(window, MONITOR_DEFAULTTONULL);
            let mut info = MONITORINFO {
                cbSize: std::mem::size_of::<MONITORINFO>() as u32,
                ..Default::default()
            };
            let mut origin = POINT::default();
            let mut bounds = RECT::default();
            if monitor.is_null()
                || GetMonitorInfoW(monitor, &mut info) == 0
                || GetClientRect(window, &mut bounds) == 0
                || ClientToScreen(window, &mut origin) == 0
            {
                return Ok(None);
            }
            let rect = info.rcMonitor;
            let style = GetWindowLongW(window, GWL_STYLE) as u32;
            Ok(game_bounds(
                origin.x - rect.left,
                origin.y - rect.top,
                bounds.right,
                bounds.bottom,
                rect.right - rect.left,
                rect.bottom - rect.top,
                style != 0 && style & WS_CAPTION == 0,
            )
            .then_some(monitor as usize as u32))
        }
    }

    fn retry(&mut self, reason: String) -> FramePoll {
        self.session = None;
        self.failures += 1;
        if self.failures >= 24 {
            return FramePoll::Closed(reason);
        }
        self.next = Instant::now() + Duration::from_millis(120);
        FramePoll::Idle
    }
}

impl FrameSource for GameCapture {
    fn next_frame(&mut self) -> Result<RawFrame, String> {
        match self.poll_frame() {
            FramePoll::Frame(frame) => Ok(frame),
            FramePoll::Idle => Err("Waiting for the game".into()),
            FramePoll::Closed(e) | FramePoll::Failed(e) => Err(e),
        }
    }

    fn set_capture_fps(&mut self, fps: u8) {
        self.interval = Duration::from_secs_f64(1.0 / f64::from(fps.max(1)));
    }

    fn take_discontinuity(&mut self) -> bool {
        std::mem::take(&mut self.changed)
    }

    fn poll_frame(&mut self) -> FramePoll {
        std::thread::sleep(self.next.saturating_duration_since(Instant::now()));
        let display = match self.target() {
            Err(reason) => return FramePoll::Closed(reason),
            Ok(None) => {
                self.session = None;
                self.next = Instant::now() + Duration::from_millis(80);
                return FramePoll::Idle;
            }
            Ok(Some(id)) => id,
        };
        self.next = (self.next + self.interval).max(Instant::now());
        if self.session.as_ref().map(|(id, _)| *id) != Some(display) {
            self.session = None;
            match DesktopDuplication::open(display) {
                Ok(output) => self.session = Some((display, output)),
                Err(reason) => return self.retry(reason),
            }
            self.changed = true;
        }
        let Some((_, output)) = self.session.as_mut() else {
            return FramePoll::Idle;
        };
        let result = output.poll(40);
        // Alt+Tab, window destruction or a display switch during AcquireNextFrame
        // must invalidate even a successfully acquired picture.
        match self.target() {
            Err(reason) => return FramePoll::Closed(reason),
            Ok(after) if !same_game_output(display, after) => {
                self.session = None;
                return FramePoll::Idle;
            }
            Ok(_) => {}
        }
        match result {
            Ok(Some(frame)) => {
                self.failures = 0;
                FramePoll::Frame(frame)
            }
            Ok(None) => FramePoll::Idle,
            Err(reason) => self.retry(reason),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recognizes_stretched_and_native_4_3_without_accepting_a_normal_window() {
        assert!(game_bounds(0, 0, 1280, 960, 1920, 1080, true));
        assert!(game_bounds(0, 0, 1024, 768, 1024, 768, false));
        assert!(game_bounds(320, 60, 1280, 960, 1920, 1080, true));
        assert!(!game_bounds(0, 0, 1280, 960, 1920, 1080, false));
        assert!(!game_bounds(80, 45, 1280, 960, 1920, 1080, true));
        assert!(!game_bounds(0, 0, 0, 0, 1920, 1080, true));
    }

    #[test]
    fn discard_if_focus_or_output_changed_during_acquire() {
        assert!(same_game_output(42, Some(42)));
        assert!(!same_game_output(42, Some(2)));
        assert!(!same_game_output(42, None));
    }
}
