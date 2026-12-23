use super::RawFrame;
use std::time::{Duration, Instant};
#[derive(Debug, PartialEq, Eq)]
enum Action {
    Keep,
    Reopen,
    Alternate,
}

struct Health {
    failures: u8,
    awaiting_monitor: bool,
    window_retried: bool,
    last_picture: Instant,
    black_since: Option<Instant>,
    probe_after: Instant,
    /// Samples of the last picture, to tell a still screen from a capture that went silent.
    seen: Option<Samples>,
    /// Set while a session that was opened again because of silence owes its first picture.
    checking: Option<Samples>,
    quiet_limit: Duration,
    session_started: Instant,
}

type Samples = [[u8; 3]; 16 * 24];

/// A coarse grid of pixels without alpha. No desktop content is scanned or kept beyond it.
fn samples(frame: &RawFrame) -> Option<Samples> {
    let (w, h) = (frame.width as usize, frame.height as usize);
    if w == 0 || h == 0 { return None; }
    let mut out = [[0; 3]; 16 * 24];
    for (i, sample) in out.iter_mut().enumerate() {
        let (x, y) = (i % 24, i / 24);
        let offset = 4 * ((2 * y + 1) * h / 32 * w + (2 * x + 1) * w / 48);
        sample.copy_from_slice(frame.data.get(offset..offset + 3)?);
    }
    Some(out)
}

/// A capture that has sent nothing for this long is checked against a new session, which always
/// starts with the current picture. The pause doubles as long as the screen really stands still.
const QUIET_CHECK: Duration = Duration::from_secs(20);
const LONGEST_QUIET_CHECK: Duration = Duration::from_secs(300);

impl Health {
    fn new(now: Instant) -> Self {
        Self {
            failures: 0,
            awaiting_monitor: false,
            window_retried: false,
            last_picture: now,
            black_since: None,
            probe_after: now,
            seen: None,
            checking: None,
            quiet_limit: QUIET_CHECK,
            session_started: now,
        }
    }
    fn lost(&mut self, now: Instant) -> Action {
        self.failures += 1;
        self.last_picture = now;
        if self.failures >= 3 {
            self.failures = 0;
            Action::Alternate
        } else {
            Action::Reopen
        }
    }
    // There is no alternate desktop backend under a window-only permission.
    // Retry WGC once, then wait for a real picture instead of cycling sessions.
    fn inspect_window(
        &mut self,
        frame: Option<&RawFrame>,
        fullscreen: bool,
        now: Instant,
    ) -> Action {
        if self.inspect(frame, fullscreen, now) == Action::Alternate {
            if !self.window_retried {
                self.window_retried = true;
                return Action::Reopen;
            }
        } else if frame.is_some() && self.black_since.is_none() {
            self.window_retried = false;
        }
        Action::Keep
    }

    /// Whether a monitor has been silent for so long that its session needs a check. A window is
    /// left alone: a minimized one is silent for hours and has no other picture to offer.
    fn check_quiet(&mut self, now: Instant) -> bool {
        if self.seen.is_none() || now.saturating_duration_since(self.session_started) < self.quiet_limit { return false; }
        self.checking = self.seen;
        self.session_started = now;
        true
    }

    fn inspect(&mut self, frame: Option<&RawFrame>, fullscreen: bool, now: Instant) -> Action {
        if let Some(frame) = frame {
            self.failures = 0;
            self.last_picture = now;
            self.awaiting_monitor = false;
            self.session_started = now;
            let grid = samples(frame);
            self.quiet_limit = match self.checking.take() {
                // The same picture as before the check: the screen just stands still.
                Some(before) if Some(before) == grid => (self.quiet_limit * 2).min(LONGEST_QUIET_CHECK),
                _ => QUIET_CHECK,
            };
            let black = grid.is_some_and(|grid| grid.iter().flatten().all(|&c| c <= 3));
            self.seen = grid;
            if !black {
                self.black_since = None;
                return Action::Keep;
            }
            self.black_since.get_or_insert(now);
        }
        let blank = self
            .black_since
            .is_some_and(|start| now.duration_since(start) >= Duration::from_secs(1));
        let silent = (self.awaiting_monitor || fullscreen)
            && now.duration_since(self.last_picture) >= Duration::from_secs(2);
        if (now >= self.probe_after || self.awaiting_monitor) && (blank || silent) {
            self.probe_after = now + Duration::from_secs(8);
            self.black_since = None;
            self.last_picture = now;
            Action::Alternate
        } else {
            Action::Keep
        }
    }
}

#[cfg(windows)]
mod windows_source {
    use super::super::{FramePoll, FrameSource, MonitorSource, WgcSource, WindowSource};
    use super::*;
    use finch_screen::DesktopDuplication;

    enum Backend {
        Desktop(DesktopDuplication),
        Graphics(Box<dyn FrameSource>),
    }

    /// `check` tells whether the source is still the selected one, and full screen; `find` gives the
    /// present id of a monitor that came back under another one.
    pub struct RecoveringSource {
        monitor: bool,
        id: u32,
        fps: u8,
        requested_fps: u8,
        source: Option<Backend>,
        desktop: bool,
        health: Health,
        next: Instant,
        changed: bool,
        check: Box<dyn Fn(u32) -> Option<bool> + Send>,
        find: Box<dyn Fn() -> Option<u32> + Send>,
        previous_fullscreen: bool,
        attempts: u32,
    }

    impl RecoveringSource {
        pub fn new(
            id: u32,
            fps: u8,
            monitor: bool,
            initial: Box<dyn FrameSource>,
            check: Box<dyn Fn(u32) -> Option<bool> + Send>,
            find: Box<dyn Fn() -> Option<u32> + Send>,
        ) -> Self {
            let now = Instant::now();
            Self {
                monitor,
                id,
                fps,
                requested_fps: fps,
                source: Some(Backend::Graphics(initial)),
                desktop: false,
                health: Health::new(now),
                next: now,
                changed: false,
                check,
                find,
                previous_fullscreen: false,
                attempts: 0,
            }
        }

        fn switch(&mut self, desktop: bool) {
            self.desktop = desktop && self.monitor;
            self.source = None;
            self.changed = true;
        }

        fn reopen(&mut self) -> Result<Backend, String> {
            // The desktop backend is unreachable for a window-only permission.
            if self.desktop && self.monitor {
                return DesktopDuplication::open(self.id).map(Backend::Desktop);
            }
            let source = if self.monitor {
                WgcSource::monitor(self.id, self.requested_fps)
            } else {
                WgcSource::window(self.id, self.requested_fps)
            };
            let capture: Box<dyn FrameSource> = match source {
                Ok(mut wgc) => {
                    wgc.set_capture_fps(self.fps);
                    Box::new(wgc)
                }
                Err(_) if self.monitor => Box::new(MonitorSource(self.id as usize)),
                Err(_) => Box::new(WindowSource(self.id)),
            };
            Ok(Backend::Graphics(capture))
        }

        fn retry(&mut self, reason: String) -> FramePoll {
            self.attempts += 1;
            if self.attempts >= 24 {
                return FramePoll::Closed(reason);
            }
            if self.monitor && let Some(id) = (self.find)() { self.id = id; }
            let alternate = self.health.lost(Instant::now()) == Action::Alternate;
            tracing::debug!(attempt=self.attempts, %reason,"Reopening capture after display change");
            self.switch(self.desktop ^ alternate);
            std::thread::sleep(Duration::from_millis(100));
            FramePoll::Idle
        }
    }

    impl FrameSource for RecoveringSource {
        fn set_capture_fps(&mut self, fps: u8) {
            self.fps = fps;
            if let Some(Backend::Graphics(source)) = self.source.as_mut() {
                source.set_capture_fps(fps);
            }
        }
        fn next_frame(&mut self) -> Result<RawFrame, String> {
            match self.poll_frame() {
                FramePoll::Frame(f) => Ok(f),
                FramePoll::Idle => Err("Waiting for display".into()),
                FramePoll::Closed(e) | FramePoll::Failed(e) => Err(e),
            }
        }
        fn take_discontinuity(&mut self) -> bool {
            std::mem::take(&mut self.changed)
        }

        fn poll_frame(&mut self) -> FramePoll {
            std::thread::sleep(self.next.saturating_duration_since(Instant::now()));
            let now = Instant::now();
            let interval = Duration::from_micros(1_000_000 / u64::from(self.fps.max(1)));
            self.next = (self.next + interval).max(now);
            let Some(fullscreen) = (self.check)(self.id) else {
                if self.monitor {
                    return self.retry("Selected display is unavailable".into());
                }
                return FramePoll::Closed("The shared window was closed".into());
            };
            if fullscreen != self.previous_fullscreen {
                self.previous_fullscreen = fullscreen;
                // A window stays bound to the same HWND on Alt+Tab. Keep WGC
                // alive across the mode change unless it actually stops working.
                if self.monitor {
                    self.switch(fullscreen);
                }
                self.health = Health::new(now);
            }
            if self.source.is_none() {
                match self.reopen() {
                    Ok(source) => {
                        self.source = Some(source);
                        self.health.awaiting_monitor = self.monitor;
                        self.health.last_picture = Instant::now();
                    }
                    Err(e) => return self.retry(e),
                }
            }
            let result = match self.source.as_mut().unwrap() {
                Backend::Graphics(source) => source.poll_frame(),
                Backend::Desktop(source) => match source.poll(50) {
                    Ok(Some(frame)) => FramePoll::Frame(frame),
                    Ok(None) => FramePoll::Idle,
                    Err(e) => return self.retry(e),
                },
            };
            let picture = match &result {
                FramePoll::Frame(frame) => {
                    self.attempts = 0;
                    Some(frame)
                }
                FramePoll::Idle => None,
                FramePoll::Closed(e) | FramePoll::Failed(e) => return self.retry(e.clone()),
            };
            let action = if self.monitor {
                self.health.inspect(picture, fullscreen, Instant::now())
            } else {
                self.health
                    .inspect_window(picture, fullscreen, Instant::now())
            };
            match action {
                Action::Keep if picture.is_none() && self.monitor && self.health.check_quiet(Instant::now()) => {
                    self.switch(self.desktop);
                    FramePoll::Idle
                }
                Action::Keep => result,
                Action::Reopen | Action::Alternate => {
                    self.switch(action == Action::Alternate && !self.desktop);
                    FramePoll::Idle
                }
            }
        }
    }
}

#[cfg(windows)]
pub use windows_source::RecoveringSource;

#[cfg(test)]
mod tests {
    use super::*;
    use bytes::Bytes;
    use finch_screen::PixelFormat;
    fn picture(value: u8) -> RawFrame {
        RawFrame::new(
            32,
            32,
            PixelFormat::Bgra,
            Bytes::from([value, value, value, 255].repeat(1024)),
        )
    }
    #[cfg(windows)]
    #[test]
    fn window_keeps_its_capture_session_across_fullscreen_and_alt_tab() {
        use super::super::{FramePoll, FrameSource};
        struct Game;
        impl FrameSource for Game {
            fn next_frame(&mut self) -> Result<RawFrame, String> {
                Ok(picture(90))
            }
        }
        let modes = std::cell::Cell::new(0);
        let mut source = RecoveringSource::new(
            0,
            60,
            false,
            Box::new(Game),
            Box::new(move |_| {
                let i = modes.get();
                modes.set(i + 1);
                Some(i == 1)
            }),
            Box::new(|| None),
        );
        for _ in 0..3 {
            assert!(matches!(source.poll_frame(), FramePoll::Frame(_)));
            assert!(!source.take_discontinuity());
        }
    }

    #[cfg(windows)]
    #[test]
    fn a_monitor_that_returns_with_another_id_is_followed() {
        use super::super::{FramePoll, FrameSource};
        use std::sync::{Arc, atomic::{AtomicU32, Ordering}};
        struct Gone;
        impl FrameSource for Gone {
            fn next_frame(&mut self) -> Result<RawFrame, String> { Err("gone".into()) }
        }
        let asked = Arc::new(AtomicU32::new(0));
        let last = asked.clone();
        let mut source = RecoveringSource::new(5, 60, true, Box::new(Gone),
            Box::new(move |id| { last.store(id, Ordering::SeqCst); (id == 9).then_some(false) }),
            Box::new(|| Some(9)));
        for _ in 0..3 { assert!(matches!(source.poll_frame(), FramePoll::Idle)); }
        assert_eq!(asked.load(Ordering::SeqCst), 9);
    }

    #[test]
    fn a_silent_monitor_is_checked_and_a_still_one_ever_less_often() {
        let t = Instant::now();
        let sec = Duration::from_secs;
        let mut health = Health::new(t);
        assert!(!health.check_quiet(t + sec(60)), "nothing captured yet: other rules apply");
        health.inspect(Some(&picture(90)), false, t);
        let mut now = t;
        let mut pauses = Vec::new();
        for _ in 0..6 {
            let from = now;
            while !health.check_quiet(now) { now += sec(1); }
            pauses.push((now - from).as_secs());
            // The new session shows the same picture.
            health.inspect(Some(&picture(90)), false, now);
        }
        assert_eq!(pauses, [20, 40, 80, 160, 300, 300]);
        while !health.check_quiet(now) { now += sec(1); }
        health.inspect(Some(&picture(120)), false, now);
        assert!(health.check_quiet(now + sec(20)), "the old session had gone silent, so stay alert");
    }

    #[test]
    fn window_retries_once_per_blackout_until_picture_recovers() {
        let t = Instant::now();
        let mut health = Health::new(t);
        for (sec, level, expected) in [
            (0, 0, Action::Keep),
            (2, 0, Action::Reopen),
            (12, 0, Action::Keep),
            (14, 90, Action::Keep),
            (15, 0, Action::Keep),
            (17, 0, Action::Reopen),
        ] {
            assert_eq!(
                health.inspect_window(Some(&picture(level)), true, t + Duration::from_secs(sec)),
                expected
            );
        }
    }

    #[cfg(windows)]
    #[test]
    #[ignore = "requires a Windows desktop with both capture APIs"]
    fn real_capture_switches_and_signals_refresh() {
        use super::super::{FramePoll, FrameSource, WgcSource};
        use std::sync::{
            Arc,
            atomic::{AtomicBool, Ordering},
        };
        let monitor = finch_screen::list_monitors()
            .unwrap()
            .into_iter()
            .find(|m| m.is_primary)
            .unwrap();
        let initial = WgcSource::monitor(monitor.id, 30).unwrap();
        let mode = Arc::new(AtomicBool::new(false));
        let check = mode.clone();
        let mut source = RecoveringSource::new(
            monitor.id,
            30,
            true,
            Box::new(initial),
            Box::new(move |_| Some(check.load(Ordering::SeqCst))),
            Box::new(|| None),
        );
        for (fullscreen, expected_reset) in [(false, false), (true, true), (false, true)] {
            mode.store(fullscreen, Ordering::SeqCst);
            let start = Instant::now();
            loop {
                assert!(start.elapsed() < Duration::from_secs(5));
                match source.poll_frame() {
                    FramePoll::Frame(frame) => {
                        assert_eq!((frame.width, frame.height), (monitor.width, monitor.height));
                        assert!(
                            frame
                                .data
                                .as_chunks::<4>()
                                .0
                                .iter()
                                .any(|p| p[0] > 8 || p[1] > 8 || p[2] > 8)
                        );
                        assert_eq!(source.take_discontinuity(), expected_reset);
                        assert!(!source.take_discontinuity());
                        break;
                    }
                    FramePoll::Idle => continue,
                    FramePoll::Closed(e) | FramePoll::Failed(e) => panic!("{e}"),
                }
            }
        }
    }

    #[test]
    fn fullscreen_loss_reopens_before_switching_backend() {
        let start = Instant::now();
        let mut h = Health::new(start);
        assert_eq!(h.lost(start), Action::Reopen);
        assert_eq!(h.lost(start + Duration::from_millis(300)), Action::Reopen);
        assert_eq!(
            h.lost(start + Duration::from_millis(600)),
            Action::Alternate
        );
        assert_eq!(
            h.inspect(Some(&picture(90)), false, start + Duration::from_secs(2)),
            Action::Keep
        );
        assert_eq!(h.lost(start + Duration::from_secs(3)), Action::Reopen);
    }

    #[test]
    fn opaque_black_triggers_once_but_scene_cuts_and_static_desktop_do_not() {
        let t = Instant::now();
        let mut h = Health::new(t);
        let black = picture(0);
        let sec = Duration::from_secs;
        assert_eq!(h.inspect(Some(&black), true, t), Action::Keep);
        assert_eq!(
            h.inspect(Some(&picture(10)), true, t + sec(1)),
            Action::Keep
        );
        assert_eq!(h.inspect(None, false, t + sec(10)), Action::Keep);
        assert_eq!(h.inspect(Some(&black), true, t + sec(11)), Action::Keep);
        assert_eq!(
            h.inspect(Some(&black), true, t + sec(13)),
            Action::Alternate
        );
        assert_eq!(h.inspect(Some(&black), true, t + sec(14)), Action::Keep);
    }

    #[test]
    fn silent_reopened_monitor_recovers_even_on_the_desktop() {
        let start = Instant::now();
        let mut h = Health::new(start);
        h.awaiting_monitor = true;
        assert_eq!(
            h.inspect(None, false, start + Duration::from_secs(3)),
            Action::Alternate
        );
        h.inspect(Some(&picture(80)), false, start + Duration::from_secs(4));
        assert_eq!(
            h.inspect(None, false, start + Duration::from_secs(30)),
            Action::Keep
        );
    }

    #[test]
    fn silent_fullscreen_recovers_without_restarting_minimized_windows() {
        let t = Instant::now();
        let mut h = Health::new(t);
        assert_eq!(
            h.inspect(None, false, t + Duration::from_secs(8)),
            Action::Keep
        );
        assert_eq!(
            h.inspect(None, true, t + Duration::from_secs(9)),
            Action::Alternate
        );
    }
}
