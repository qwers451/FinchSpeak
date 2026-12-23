//! BBR for a live stream.
//!
//! Every ten seconds BBR holds its window below the bandwidth-delay product for a moment, to see
//! the round trip time without a queue. A steady stream does not fit through that: a tenth of a
//! second of voice and video piles up, which shows as a hitch every ten seconds on a perfect link.
//! The window here never falls below what the connection has recently delivered within one shortest
//! round trip. That sustains the stream but cannot build a queue: with a queue in place the same
//! amount drains it.
use std::any::Any;
use std::sync::Arc;
use std::time::{Duration, Instant};

use quinn::congestion::{BbrConfig, Controller, ControllerFactory, ControllerMetrics};

#[derive(Default)]
pub struct LiveBbrConfig(Arc<BbrConfig>);

impl ControllerFactory for LiveBbrConfig {
    fn build(self: Arc<Self>, now: Instant, current_mtu: u16) -> Box<dyn Controller> {
        Box::new(LiveBbr {
            inner: self.0.clone().build(now, current_mtu),
            delivered: Delivered { since: now, bytes: 0, rate: 0.0 },
            shortest_rtt: Duration::ZERO,
            mtu: u64::from(current_mtu),
        })
    }
}

/// Bytes acknowledged per second, over the last completed window.
#[derive(Clone)]
struct Delivered {
    since: Instant,
    bytes: u64,
    rate: f64,
}

/// Longer than the pause BBR makes, so that the pause does not lower the rate it is judged by.
const RATE_WINDOW: Duration = Duration::from_millis(500);

impl Delivered {
    fn add(&mut self, now: Instant, bytes: u64) {
        self.bytes += bytes;
        let span = now.saturating_duration_since(self.since);
        if span >= RATE_WINDOW {
            let rate = self.bytes as f64 / span.as_secs_f64();
            // Follow a rising rate at once and a falling one by halves.
            self.rate = rate.max((self.rate + rate) / 2.0);
            (self.since, self.bytes) = (now, 0);
        }
    }
}

struct LiveBbr {
    inner: Box<dyn Controller>,
    delivered: Delivered,
    shortest_rtt: Duration,
    mtu: u64,
}

impl LiveBbr {
    fn floor(&self) -> u64 {
        (self.delivered.rate * self.shortest_rtt.as_secs_f64() * 1.25) as u64 + 2 * self.mtu
    }
}

impl Controller for LiveBbr {
    fn on_sent(&mut self, now: Instant, bytes: u64, last_packet_number: u64) {
        self.inner.on_sent(now, bytes, last_packet_number);
    }

    fn on_ack(&mut self, now: Instant, sent: Instant, bytes: u64, app_limited: bool, rtt: &quinn_proto::RttEstimator) {
        self.delivered.add(now, bytes);
        self.shortest_rtt = rtt.min();
        self.inner.on_ack(now, sent, bytes, app_limited, rtt);
    }

    fn on_end_acks(&mut self, now: Instant, in_flight: u64, app_limited: bool, largest_packet_num_acked: Option<u64>) {
        self.inner.on_end_acks(now, in_flight, app_limited, largest_packet_num_acked);
    }

    fn on_congestion_event(&mut self, now: Instant, sent: Instant, is_persistent_congestion: bool, lost_bytes: u64) {
        self.inner.on_congestion_event(now, sent, is_persistent_congestion, lost_bytes);
        if is_persistent_congestion { self.delivered.rate = 0.0; }
    }

    fn on_mtu_update(&mut self, new_mtu: u16) {
        self.mtu = u64::from(new_mtu);
        self.inner.on_mtu_update(new_mtu);
    }

    fn window(&self) -> u64 {
        self.inner.window().max(self.floor())
    }

    fn metrics(&self) -> ControllerMetrics {
        let mut metrics = self.inner.metrics();
        metrics.congestion_window = self.window();
        metrics
    }

    fn clone_box(&self) -> Box<dyn Controller> {
        Box::new(Self {
            inner: self.inner.clone_box(),
            delivered: self.delivered.clone(),
            shortest_rtt: self.shortest_rtt,
            mtu: self.mtu,
        })
    }

    fn initial_window(&self) -> u64 {
        self.inner.initial_window()
    }

    fn into_any(self: Box<Self>) -> Box<dyn Any> {
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Always as small as BBR gets during its pause.
    struct Paused;
    impl Controller for Paused {
        fn on_congestion_event(&mut self, _: Instant, _: Instant, _: bool, _: u64) {}
        fn on_mtu_update(&mut self, _: u16) {}
        fn window(&self) -> u64 { 4_800 }
        fn clone_box(&self) -> Box<dyn Controller> { Box::new(Paused) }
        fn initial_window(&self) -> u64 { 4_800 }
        fn into_any(self: Box<Self>) -> Box<dyn Any> { self }
    }

    #[test]
    fn the_window_sustains_the_delivered_rate_and_nothing_more() {
        let start = Instant::now();
        let mut live = LiveBbr {
            inner: Box::new(Paused),
            delivered: Delivered { since: start, bytes: 0, rate: 0.0 },
            shortest_rtt: Duration::from_millis(40),
            mtu: 1_200,
        };
        assert_eq!(live.window(), 4_800, "nothing delivered yet");
        // 8 Mbps: 10 kB every 10 ms.
        for i in 1..=100 { live.delivered.add(start + Duration::from_millis(i * 10), 10_000); }
        let in_one_trip = 1_000_000 * 40 / 1_000;
        assert!(live.window() >= in_one_trip && live.window() <= in_one_trip * 3 / 2, "{}", live.window());
        // A link that got narrow is not flooded for long.
        for i in 101..=500 { live.delivered.add(start + Duration::from_millis(i * 10), 1_000); }
        assert!(live.window() < 12_000, "{}", live.window());
        live.on_congestion_event(start, start, true, 1_000);
        assert_eq!(live.window(), 4_800);
    }
}
