use std::time::{Duration, Instant};

use finch_protocol::activities::{ChessClock, ChessColor};

use crate::music::queue::now_ms;

#[derive(Default)]
pub(super) struct Clock {
    base: u16,
    increment: u8,
    white: Duration,
    black: Duration,
    active: Option<(ChessColor, Instant)>,
    pub(super) flagged: Option<ChessColor>,
    pub(super) rematch: Option<ChessColor>,
}

impl Clock {
    pub(super) fn new(base: u16, increment: u8) -> Self {
        let time = Duration::from_secs(base.into());
        Self { base, increment, white: time, black: time, ..Self::default() }
    }

    pub(super) fn enabled(&self) -> bool {
        self.base != 0
    }

    pub(super) fn fresh(&self) -> Self {
        Self::new(self.base, self.increment)
    }

    fn bank(&mut self, side: ChessColor) -> &mut Duration {
        match side {
            ChessColor::White => &mut self.white,
            ChessColor::Black => &mut self.black,
        }
    }

    pub(super) fn remaining(&self, now: Instant) -> Option<Duration> {
        self.active.map(|(_, end)| end.saturating_duration_since(now))
    }

    pub(super) fn expire(&mut self, now: Instant) -> Option<ChessColor> {
        let (side, end) = self.active?;
        if now < end {
            return None;
        }
        self.active = None;
        self.flagged = Some(side);
        *self.bank(side) = Duration::ZERO;
        Some(side)
    }

    /// Settle the previous turn exactly once. A draw offer keeps its original deadline.
    pub(super) fn update(&mut self, turn: ChessColor, running: bool, now: Instant) {
        if !self.enabled() {
            return;
        }
        if let Some((side, end)) = self.active {
            if side == turn && running {
                return;
            }
            let bonus = if side != turn { Duration::from_secs(self.increment.into()) } else { Duration::ZERO };
            *self.bank(side) = end.saturating_duration_since(now) + bonus;
        }
        self.active = running.then(|| (turn, now + *self.bank(turn)));
    }

    pub(super) fn snapshot(&self) -> ChessClock {
        let remaining = self.remaining(Instant::now()).map(|d| d.as_millis() as u64);
        let time = |side, bank: Duration| {
            if self.active.is_some_and(|(s, _)| s == side) {
                remaining.unwrap_or_default()
            } else {
                bank.as_millis() as u64
            }
        };
        ChessClock {
            base_seconds: self.base,
            increment_seconds: self.increment,
            white_ms: time(ChessColor::White, self.white),
            black_ms: time(ChessColor::Black, self.black),
            deadline_ms: remaining.map(|ms| now_ms() + ms),
            flagged: self.flagged,
            rematch: self.rematch,
        }
    }
}
