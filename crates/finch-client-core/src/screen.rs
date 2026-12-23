//! Screen sharing media path (AUD-018): capture frames -> H.264 -> key frame stream / datagrams on
//! the sending side, and the receiving state machine that decides when a frame may be decoded.
//!
//! Everything here is synchronous and network-free so it can be tested without a server; the
//! Tauri app glues it to a [`Session`](crate::session::Session).

#[cfg(any(windows, test))]
mod recovery;
#[cfg(test)]
mod bench;
#[cfg(windows)]
pub use recovery::RecoveringSource;

use std::borrow::Cow;
use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use bytes::Bytes;
use finch_protocol::media::{MediaHeader, MediaPacket, MAX_KEYFRAME_BYTES, MEDIA_HEADER_SIZE};
use finch_screen::{
    slice_p_frame_with_chunk, AssembledFrame, EncodeOutcome, FrameAssembler, FrameEncoder, H264EncoderError,
    H264VideoEncoder, PixelFormat, RawFrame, VideoEncoderConfig, MAX_HEIGHT, MAX_WIDTH,
};
use thiserror::Error;

use crate::session::LiveKeyframe;

/// Normal retries. A confirmed stall can use the server’s second slot per second.
pub const KEYFRAME_REQUEST_INTERVAL: Duration = Duration::from_secs(1);
/// A key frame stream that has not finished after this long is given up on.
pub const KEYFRAME_STREAM_TIMEOUT: Duration = Duration::from_secs(3);

#[derive(Debug, Error)]
pub enum ScreenError {
    #[error("video encoder: {0}")]
    Encoder(#[from] H264EncoderError),
    #[error("frame is too small to encode ({0}x{1})")]
    FrameTooSmall(u32, u32),
}

/// What to share and how.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ShareConfig {
    pub fps: u8,
    /// `None` picks a bitrate from the picture size.
    pub bitrate_bps: Option<u32>,
}

impl Default for ShareConfig {
    fn default() -> Self {
        Self { fps: 30, bitrate_bps: None }
    }
}

/// Largest picture for shares up to 30 FPS; faster shares are limited to 1080p.
pub const MAX_WIDTH_60: u32 = 1920;
pub const MAX_HEIGHT_60: u32 = 1080;

impl ShareConfig {
    /// The largest picture this share sends.
    pub fn size_limit(&self) -> (u32, u32) {
        if self.fps > 30 {
            // Below 6 Mbps full HD motion has too few bits per pixel: fewer, cleaner
            // pixels look better. Automatic starts at full HD and adapts.
            if self.bitrate_bps.is_some_and(|rate| rate < 6_000_000) {
                return (1280, 720);
            }
            (MAX_WIDTH_60, MAX_HEIGHT_60)
        } else {
            (MAX_WIDTH, MAX_HEIGHT)
        }
    }
}

fn default_bitrate(width: u32, height: u32, fps: u8) -> u32 {
    if fps > 30 {
        let bits = u64::from(width) * u64::from(height) * u64::from(fps) / 18;
        return bits.clamp(1_000_000, 6_000_000) as u32;
    }
    let bits = u64::from(width) * u64::from(height) * u64::from(fps) / 12;
    bits.clamp(1_000_000, 8_000_000) as u32
}

/// One encoded frame, ready to send.
#[derive(Debug)]
pub enum OutgoingVideo {
    /// Send on its own uni-directional stream (`header` first, then `data`).
    KeyFrame { header: MediaHeader, data: Bytes },
    /// Complete datagrams (header + payload), in order.
    Delta(Vec<Bytes>),
    /// The frame could not be sent (too big for the datagram limit); the next one is a key
    /// frame, so viewers resynchronise instead of decoding garbage.
    Dropped,
    /// The encoder skipped the frame to hold the bitrate. Nothing is sent; the sequence goes on
    /// unchanged, and no key frame is needed.
    Skipped,
}

/// Builds the encoder of a share for a picture size and rate.
pub type EncoderFactory = Box<dyn Fn(VideoEncoderConfig) -> Result<Box<dyn FrameEncoder>, H264EncoderError> + Send>;

/// Software baseline for standalone packetizers. A running share selects the preferred encoder.
fn openh264_encoder(config: VideoEncoderConfig) -> Result<Box<dyn FrameEncoder>, H264EncoderError> {
    Ok(Box::new(H264VideoEncoder::with_config(config)?))
}

/// Turns raw captured frames into packets for one screen share.
pub struct ScreenPacketizer {
    config: ShareConfig,
    channel_id: u32,
    sender_peer_id: u32,
    factory: EncoderFactory,
    encoder: Option<Box<dyn FrameEncoder>>,
    /// A raise being prepared while the current encoder keeps playing.
    upgrade: Option<PendingEncoder>,
    /// The same picture quality for a new source size or pace, prepared the same way.
    replacement: Option<(PendingEncoder, VideoEncoderConfig)>,
    rollback: Option<std::sync::mpsc::Receiver<Box<dyn FrameEncoder>>>,
    sequence: u16,
    // Encoders restart their local counter on each quality change.
    next_frame_id: u16,
    previous_limits: Vec<(u32, u32)>,
    epoch: u8,
    force_key: bool,
    /// Current target rate (`None` until the first frame says how big the picture is).
    bitrate_bps: Option<u32>,
    /// Rate the share started with; recovery never goes above it.
    start_bitrate_bps: Option<u32>,
    /// When viewers recently reported losses (ms on the share's clock).
    losses_ms: VecDeque<u32>,
    /// When the rate last changed or the last loss happened.
    last_event_ms: u32,
    last_congestion_cut: Option<u32>,
    last_viewer_stall: Option<u32>,
    /// When somebody started to watch a share that nobody watched.
    audience_since: Option<u32>,
    /// Loss reports that followed each other closely enough to be one stall.
    stall_reports: u32,
    /// The last reduction below a rate that had been playing, not the undoing of a failed raise.
    last_reduction: Option<u32>,
    /// The last upward step, while it may still turn out to be too much.
    recovery_trial: Option<RecoveryTrial>,
    recovery_wait_ms: u32,
    /// When quality last went up; a reduction soon after makes the next attempt wait longer.
    last_raise: Option<u32>,
    failed_raises: u32,
    /// Current limit, never larger than the original share.
    size_limit: (u32, u32),
    /// The bitrate was picked from the picture size (not given in the config).
    auto_bitrate: bool,
    /// The automatic bitrate for the current source size.
    auto_target: Option<u32>,
    /// Pictures per second actually encoded; an overloaded computer halves them.
    pace: u8,
    encoder_pace: u8,
    /// Size of the last captured picture and when it last changed.
    source: Option<((u32, u32), u32)>,
    /// When the current encoder started to stretch a source of another size.
    stretched_since: Option<u32>,
    /// The settled size an encoder is being prepared for.
    resize_to: Option<(u32, u32)>,
    /// Preparing a second encoder failed: replace the first one instead of trying that forever.
    single_session: bool,
    /// The last picture came from an encoder that was started for it.
    started_encoder: bool,
    /// Raises in a row that held.
    climb: u32,
}

type PendingEncoder = std::sync::mpsc::Receiver<Box<dyn FrameEncoder>>;

/// A window being resized changes size with every picture. Its old encoder stretches them until
/// the size has settled for this long, but not longer than [`MAX_STRETCH_MS`].
const RESIZE_SETTLE_MS: u32 = 250;
const MAX_STRETCH_MS: u32 = 2_000;
/// A stall this soon after the first viewer came is about the link, not a passing disturbance.
const NEW_AUDIENCE_MS: u32 = 5_000;
/// Calm before the next raise once one has held.
const CALM_WHILE_CLIMBING_MS: u32 = 6_000;

/// This many reports within [`LOSS_WINDOW_MS`] lower the bitrate.
const LOSSES_TO_DEGRADE: usize = 3;
const LOSS_WINDOW_MS: u32 = 10_000;
/// Calm for this long raises the bitrate again.
const CALM_BEFORE_RECOVERY_MS: u32 = 12_000;
/// Longest wait after repeated failures to raise the quality.
const MAX_RECOVERY_WAIT_MS: u32 = 300_000;
/// A reduction this soon after a raise counts as a failed raise.
const RAISE_PROVEN_MS: u32 = 60_000;
/// Calm required after an isolated loss, which says little about the capacity.
const CALM_AFTER_ISOLATED_LOSS_MS: u32 = 4_000;
/// Another stall within this time of a reduction means the reduction was not enough.
const CONTINUED_STALL_MS: u32 = 10_000;
/// Reports this soon after a reduction still describe the old queue.
const QUEUE_DRAIN_MS: u32 = 1_800;
const SLOW_QUEUE_DRAIN_MS: u32 = 3_000;
const MIN_BITRATE_BPS: u32 = 500_000;
/// Sustained overload moves faster streams to this rate and 720p.
const CONGESTED_BITRATE_BPS: u32 = 3_000_000;
/// Full HD at 60 FPS returns once the rate is back to this (or to the start rate, if lower).
const FULL_HD_60_RETURN_BPS: u32 = 5_000_000;
/// 720p returns at this rate, or at half of the start rate if that is lower.
const HD_RETURN_BPS: u32 = 1_500_000;

/// The relay charges a key frame together with its header against a budget of one maximum body.
const MAX_SENT_KEYFRAME: usize = MAX_KEYFRAME_BYTES - MEDIA_HEADER_SIZE;

/// What the encoder may spend so that the share stays within `target` on the wire: every datagram
/// has a header, and with `repair` each picture has one extra datagram.
fn encoder_bitrate(target: u32, fps: u8, repair: bool) -> u32 {
    const DATAGRAM: f64 = 1140.0;
    let picture = f64::from(target) / 8.0 / f64::from(fps.max(1));
    let repair = if repair && picture > DATAGRAM { DATAGRAM } else { 0.0 };
    let payload = (picture - repair) * (1.0 - MEDIA_HEADER_SIZE as f64 / DATAGRAM);
    ((payload * 8.0 * f64::from(fps.max(1))) as u32).max(target / 20 * 17)
}

/// What to go back to when an upward step fails.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct RecoveryTrial {
    at_ms: u32,
    prior_bps: u32,
    prior_limit: (u32, u32),
}

impl ScreenPacketizer {
    pub fn new(config: ShareConfig, channel_id: u32, sender_peer_id: u32) -> Self {
        Self::with_encoder_factory(config, channel_id, sender_peer_id, Box::new(openh264_encoder))
    }

    /// [`new`](Self::new) with the encoder built by `factory` instead of OpenH264.
    pub fn with_encoder_factory(
        config: ShareConfig,
        channel_id: u32,
        sender_peer_id: u32,
        factory: EncoderFactory,
    ) -> Self {
        Self {
            config,
            channel_id,
            sender_peer_id,
            factory,
            encoder: None,
            upgrade: None,
            replacement: None,
            rollback: None,
            sequence: 0,
            next_frame_id: 0,
            previous_limits: Vec::new(),
            epoch: 0,
            force_key: false,
            bitrate_bps: config.bitrate_bps,
            start_bitrate_bps: config.bitrate_bps,
            losses_ms: VecDeque::new(),
            last_event_ms: 0,
            last_congestion_cut: None,
            last_viewer_stall: None,
            audience_since: None,
            stall_reports: 0,
            last_reduction: None,
            recovery_trial: None,
            recovery_wait_ms: CALM_BEFORE_RECOVERY_MS,
            last_raise: None,
            failed_raises: 0,
            size_limit: config.size_limit(),
            auto_bitrate: config.bitrate_bps.is_none(),
            auto_target: None,
            pace: config.fps,
            encoder_pace: config.fps,
            source: None,
            stretched_since: None,
            resize_to: None,
            single_session: false,
            started_encoder: false,
            climb: 0,
        }
    }

    /// The bitrate the encoder is currently asked for.
    pub fn bitrate_bps(&self) -> Option<u32> {
        self.bitrate_bps
    }

    /// Change the frame rate of the share. The next frame starts a new encoder (with a key
    /// frame); an automatically chosen bitrate is picked again for the new rate.
    pub fn set_fps(&mut self, fps: u8) {
        self.forget_pending();
        self.config.fps = fps;
        self.pace = fps;
        self.encoder = None;
    }

    /// Encode at most `fps` pictures per second from now on. The bitrate stays, so each picture
    /// gets a larger share of it once the encoder knows. That happens without a restart.
    pub fn set_pace(&mut self, fps: u8) {
        self.pace = fps.max(1);
        self.replacement = None;
    }

    fn forget_pending(&mut self) {
        self.upgrade = None;
        self.replacement = None;
        self.rollback = None;
        self.recovery_trial = None;
    }

    /// The limit this share had before any reduction.
    fn full_limit(&self) -> (u32, u32) {
        self.previous_limits.first().copied().unwrap_or(self.size_limit)
    }

    /// Keep an automatic bitrate suited to the source: a window that grows from a corner to the
    /// whole screen needs the bits of the whole screen, and a reduction in force stays in proportion.
    fn follow_source(&mut self, frame: &RawFrame) {
        if !self.auto_bitrate { return; }
        let limit = self.full_limit();
        let (w, h) = encoded_size_within(frame.width, frame.height, limit.0, limit.1);
        let target = default_bitrate(w, h, self.config.fps);
        if self.auto_target == Some(target) { return; }
        self.auto_target = Some(target);
        self.bitrate_bps = Some(match (self.bitrate_bps, self.start_bitrate_bps) {
            (Some(rate), Some(start)) if rate < start => {
                ((u64::from(rate) * u64::from(target) / u64::from(start)) as u32).clamp(MIN_BITRATE_BPS, target)
            }
            _ => target,
        });
        self.start_bitrate_bps = Some(target);
        self.forget_pending();
    }

    fn encoder_config(&self, (width, height): (u32, u32), rate: u32) -> VideoEncoderConfig {
        VideoEncoderConfig {
            width, height, fps: self.pace,
            bitrate_bps: encoder_bitrate(rate, self.pace, self.config.fps == 60),
        }
    }

    /// The size to encode a `source` picture at now. A size change of the source is held back
    /// while it may still go on; one asked for by the packetizer itself is not.
    fn settled_size(&mut self, source: (u32, u32), now: u32) -> (u32, u32) {
        let wanted = encoded_size_within(source.0, source.1, self.size_limit.0, self.size_limit.1);
        let changed_at = match self.source {
            Some((size, at)) if size == source => at,
            known => {
                self.source = Some((source, now));
                if known.is_none() { return wanted; }
                now
            }
        };
        let Some(current) = self.dimensions() else {
            (self.stretched_since, self.resize_to) = (None, None);
            return wanted;
        };
        if let Some(size) = self.resize_to {
            // Finish one change before the next, or a long drag never gets a new encoder.
            if size != current { return size; }
            (self.stretched_since, self.resize_to) = (None, None);
        }
        if current == wanted {
            self.stretched_since = None;
            return wanted;
        }
        let since = *self.stretched_since.get_or_insert(now);
        if now.wrapping_sub(changed_at) < RESIZE_SETTLE_MS && now.wrapping_sub(since) < MAX_STRETCH_MS {
            return current;
        }
        self.resize_to = Some(wanted);
        wanted
    }

    /// Swap in an encoder for a new size or pace once it is ready. `Err` when that needs a restart.
    fn replace_encoder(&mut self, frame: &RawFrame, size: (u32, u32)) -> Result<Option<finch_screen::EncodedFrame>, ()> {
        let rate = self.bitrate_bps.ok_or(())?;
        let config = self.encoder_config(size, rate);
        let encoder = self.encoder.as_mut().ok_or(())?;
        let resized = (encoder.width(), encoder.height()) != size;
        if !resized && self.encoder_pace == self.pace {
            self.replacement = None;
            return Ok(None);
        }
        if !resized && encoder.retime(self.pace, config.bitrate_bps) {
            self.encoder_pace = self.pace;
            return Ok(None);
        }
        if self.replacement.as_ref().is_none_or(|(_, prepared)| *prepared != config) {
            // The pace alone is not worth interrupting the picture for.
            let refused = if resized { Err(()) } else { Ok(None) };
            if self.single_session { return refused; }
            let Some(rx) = encoder.prepare_upgrade(config) else { return refused };
            self.replacement = Some((rx, config));
        }
        let Some((rx, _)) = self.replacement.as_ref() else { return Ok(None) };
        let result = rx.try_recv();
        if matches!(result, Err(std::sync::mpsc::TryRecvError::Empty)) { return Ok(None); }
        self.replacement = None;
        let idr = result.ok().and_then(|next| self.adopt(next, frame, size));
        if idr.is_some() {
            self.encoder_pace = self.pace;
            self.rollback = None;
        } else {
            self.single_session = true;
            if !resized { self.encoder_pace = self.pace; }
        }
        Ok(idr)
    }

    /// Switch to `next` if it starts this picture with a key frame that can be sent.
    fn adopt(&mut self, mut next: Box<dyn FrameEncoder>, frame: &RawFrame, size: (u32, u32)) -> Option<finch_screen::EncodedFrame> {
        if (next.width(), next.height()) != size { return None; }
        let Ok(EncodeOutcome::Frame(idr)) = next.encode_shared_bgra(frame_pixels(frame, size.0, size.1)) else { return None };
        if !idr.is_keyframe || idr.data.len() > MAX_SENT_KEYFRAME { return None; }
        self.rollback = self.encoder.replace(next).and_then(|previous| previous.prepare_rollback());
        self.force_key = false;
        Some(idr)
    }

    /// A viewer reported that it lost part of the stream (`at_ms` on the share's clock).
    /// Repeated reports mean the link cannot carry the bitrate: lower it.
    pub fn report_loss(&mut self, at_ms: u32) {
        self.upgrade = None;
        self.climb = 0;
        self.losses_ms.push_back(at_ms);
        self.last_event_ms = at_ms;
        while self.losses_ms.front().is_some_and(|&t| at_ms.wrapping_sub(t) > LOSS_WINDOW_MS) {
            self.losses_ms.pop_front();
        }
        // An isolated loss must not restart FFmpeg. Once a first reduction
        // has failed, drain congestion faster than the old 25% every 3 reports.
        let continuing = self.last_congestion_cut.is_some_and(|cut| at_ms.wrapping_sub(cut) <= 5_000);
        if self.losses_ms.len() >= if continuing { 2 } else { LOSSES_TO_DEGRADE } {
            self.losses_ms.clear();
            self.last_congestion_cut = Some(at_ms);
            if let Some(rate) = self.bitrate_bps {
                if let Some((w, h)) = self.dimensions()
                    && let Some(limit) = RESOLUTIONS.into_iter().find(|&(mw, mh)| w > mw || h > mh)
                {
                    self.lower_resolution(limit, at_ms);
                }
                let next = if continuing { rate / 2 } else { rate / 4 * 3 };
                self.set_bitrate(next.max(MIN_BITRATE_BPS).min(rate));
            }
        }
    }

    /// The first viewer has just come. Nothing is known about its link yet.
    fn audience_joined(&mut self, now: u32) {
        self.audience_since = Some(now);
    }

    /// Requests from one stalled viewer are at least 500 ms apart. Collapse
    /// simultaneous reports and distinguish a sustained stall from a single
    /// dropped frame. A long sequence of small cuts restarts FFmpeg each time.
    fn report_viewer_loss(&mut self, now: u32) {
        self.upgrade = None;
        let since = self.last_viewer_stall.map(|t| now.wrapping_sub(t));
        if since.is_some_and(|ms| ms < 450) { return; }
        self.last_viewer_stall = Some(now);
        self.stall_reports = if since.is_some_and(|ms| ms <= 1_600) { self.stall_reports + 1 } else { 1 };
        // The old queue still has to drain. If the reports go on all that time, the next one counts.
        let Some(rate) = self.bitrate_bps else { return };
        // A link this slow needs longer for the same queue.
        let drain = if rate <= CONGESTED_BITRATE_BPS / 3 { SLOW_QUEUE_DRAIN_MS } else { QUEUE_DRAIN_MS };
        if self.last_congestion_cut.is_some_and(|t| now.wrapping_sub(t) < drain) { return; }
        // Reports do not say who sent them. Two in a row can be a single loss at each of two
        // viewers, so a rate that has been playing is only given up at the third.
        // A viewer that could not even start has a link far below the rate.
        let joined = self.audience_since.is_some_and(|t| now.wrapping_sub(t) <= NEW_AUDIENCE_MS);
        let continuing = joined || self.last_reduction.is_some_and(|t| now.wrapping_sub(t) <= CONTINUED_STALL_MS);
        let trying = self.recovery_trial.is_some_and(|t| now.wrapping_sub(t.at_ms) <= LOSS_WINDOW_MS);
        if self.stall_reports < if continuing || trying { 2 } else { 3 } {
            // Scattered packet loss does not imply a sustained capacity change.
            // Ask for a short calm, without restarting the whole recovery wait.
            let credit = self.recovery_wait_ms.saturating_sub(CALM_AFTER_ISOLATED_LOSS_MS);
            if now.wrapping_sub(self.last_event_ms) > credit {
                self.last_event_ms = now.wrapping_sub(credit);
            }
            return;
        }
        (self.last_viewer_stall, self.stall_reports) = (None, 0);
        self.losses_ms.clear();
        self.last_congestion_cut = Some(now);
        self.last_event_ms = now;
        let trial = self.failed_trial(now)
            .filter(|t| t.prior_bps < rate || t.prior_limit != self.size_limit);
        let backup = self.rollback.take();
        if let Some(trial) = trial {
            // The step up did not hold. Return to exactly what played before it.
            if trial.prior_limit != self.size_limit {
                self.push_limit(trial.prior_limit);
            }
            self.set_bitrate(trial.prior_bps);
            if let Some(previous) = backup.and_then(|rx| rx.try_recv().ok()) {
                self.encoder = Some(previous);
                self.force_key = false;
            }
            return;
        }
        self.last_reduction = Some(now);
        let next = if rate <= CONGESTED_BITRATE_BPS {
            // Two reductions were not enough: the link is narrow. Do not keep the viewer
            // frozen through many small steps.
            if continuing { rate / 3 } else { rate / 2 }
        } else if continuing {
            CONGESTED_BITRATE_BPS
        } else {
            // First try fewer bits for the same picture: 8 to 6 Mbps keeps full HD.
            (rate / 4 * 3).max(CONGESTED_BITRATE_BPS)
        }.max(MIN_BITRATE_BPS).min(rate);
        let limit = if next < 900_000 { (960, 540) } else { (1280, 720) };
        if (continuing || next < CONGESTED_BITRATE_BPS)
            && (self.size_limit.0 > limit.0 || self.size_limit.1 > limit.1)
        {
            self.push_limit(limit);
        }
        self.set_bitrate(next);
    }

    /// Quality goes down at `now`. Returns the upward step it undoes, if that was recent, and
    /// makes the next attempt wait longer each time, so a limited link does not oscillate.
    fn failed_trial(&mut self, now: u32) -> Option<RecoveryTrial> {
        self.climb = 0;
        if let Some(raised) = self.last_raise.take() {
            if now.wrapping_sub(raised) <= RAISE_PROVEN_MS {
                self.failed_raises += 1;
                self.recovery_wait_ms = self.failed_wait();
            } else {
                self.failed_raises = 0;
            }
        }
        self.recovery_trial.take().filter(|t| now.wrapping_sub(t.at_ms) <= LOSS_WINDOW_MS)
    }

    /// 48, 96, 192 and then 300 seconds.
    fn failed_wait(&self) -> u32 {
        let doublings = self.failed_raises.saturating_sub(1).min(3);
        ((4 * CALM_BEFORE_RECOVERY_MS) << doublings).min(MAX_RECOVERY_WAIT_MS)
    }

    fn lower_resolution(&mut self, limit: (u32, u32), now_ms: u32) {
        self.upgrade = None;
        self.rollback = None;
        self.failed_trial(now_ms);
        self.push_limit(limit);
        self.last_event_ms = now_ms;
    }

    fn push_limit(&mut self, limit: (u32, u32)) {
        self.previous_limits.push(self.size_limit);
        self.size_limit = limit;
    }

    fn set_bitrate(&mut self, rate: u32) {
        if self.bitrate_bps != Some(rate) {
            self.bitrate_bps = Some(rate);
            // A new rate means a new encoder, which starts with a key frame.
            self.encoder = None;
        }
    }

    fn recovery_step(&self, now: u32) -> Option<(u32, (u32, u32))> {
        let (rate, start) = (self.bitrate_bps?, self.start_bitrate_bps?);
        if (rate >= start && self.previous_limits.is_empty())
            || now.wrapping_sub(self.last_event_ms) < self.recovery_wait_ms
        {
            return None;
        }
        // Feel the way with the first step. When it holds, the congestion has passed.
        let step = if self.climb == 0 { rate / 4 } else { rate / 2 };
        let next = rate.saturating_add(step).min(start);
        let limit = self.previous_limits.last().copied()
            .filter(|&(width, _)| {
                let full_hd_60 = self.config.fps > 30 && width >= MAX_WIDTH_60;
                next >= if full_hd_60 {
                    FULL_HD_60_RETURN_BPS.min(start)
                } else if width <= 1280 {
                    HD_RETURN_BPS.min(start / 2)
                } else {
                    start / 2
                }
            }).unwrap_or(self.size_limit);
        Some((next, limit))
    }

    fn maybe_recover(&mut self, now: u32) {
        let Some((rate, limit)) = self.recovery_step(now) else { return };
        self.recovery_trial = self.bitrate_bps.map(|prior_bps| RecoveryTrial {
            at_ms: now, prior_bps, prior_limit: self.size_limit,
        });
        self.last_raise = Some(now);
        self.recovery_wait_ms = CALM_WHILE_CLIMBING_MS;
        self.climb += 1;
        if limit != self.size_limit {
            self.previous_limits.pop();
            self.size_limit = limit;
        }
        self.last_event_ms = now;
        self.set_bitrate(rate);
    }

    fn try_upgrade(&mut self, frame: &RawFrame, now: u32) -> Option<finch_screen::EncodedFrame> {
        if self.recovery_trial.is_some_and(|t| now.wrapping_sub(t.at_ms) > LOSS_WINDOW_MS) {
            self.recovery_trial = None;
            self.rollback = None;
        }
        let (rate, limit) = self.recovery_step(now)?;
        let (width, height) = encoded_size_within(frame.width, frame.height, limit.0, limit.1);
        if width == 0 || height == 0 { return None; }
        if self.upgrade.is_none() && !self.single_session {
            let config = self.encoder_config((width, height), rate);
            self.upgrade = self.encoder.as_ref().and_then(|active| active.prepare_upgrade(config));
        }
        let Some(rx) = self.upgrade.as_ref() else {
            self.maybe_recover(now);
            return None;
        };
        let result = rx.try_recv();
        if matches!(result, Err(std::sync::mpsc::TryRecvError::Empty)) { return None; }
        self.upgrade = None;
        if let Some(idr) = result.ok().and_then(|next| self.adopt(next, frame, (width, height))) {
            let previous = self.encoder.take();
            self.maybe_recover(now);
            self.encoder = previous;
            self.encoder_pace = self.pace;
            return Some(idr);
        }
        // Unsupported encoder, busy GPU or changed source. Keep playing.
        // The next attempt may find the same refusal, so it replaces the encoder in place.
        self.single_session = true;
        self.last_event_ms = now;
        self.recovery_wait_ms = 4 * CALM_BEFORE_RECOVERY_MS;
        None
    }

    /// The (even) picture size currently being encoded.
    pub fn dimensions(&self) -> Option<(u32, u32)> {
        self.encoder.as_ref().map(|e| (e.width(), e.height()))
    }

    /// The next frame will be a key frame (a viewer asked, or one just joined).
    pub fn request_keyframe(&mut self) {
        self.force_key = true;
    }

    /// Encode `frame`. `timestamp` is in ms since the share started; `max_datagram` is the
    /// largest datagram the connection accepts.
    pub fn push_frame(
        &mut self,
        frame: &RawFrame,
        timestamp: u32,
        max_datagram: usize,
    ) -> Result<OutgoingVideo, ScreenError> {
        self.started_encoder = false;
        // H.264 4:2:0 needs even dimensions, and the encoder has an upper limit.
        let (w, h) = self.settled_size((frame.width, frame.height), timestamp);
        if w == 0 || h == 0 {
            return Err(ScreenError::FrameTooSmall(frame.width, frame.height));
        }
        // While a window is still being resized neither the size nor the bitrate follows it.
        if self.stretched_since.is_none() || self.resize_to.is_some() { self.follow_source(frame); }
        let mut upgraded = if self.dimensions() == Some((w, h)) { self.try_upgrade(frame, timestamp) } else { None };
        let mut size = match self.dimensions() {
            Some(raised) if upgraded.is_some() => raised,
            // A raise in place changed the limit and dropped the encoder.
            None => encoded_size_within(frame.width, frame.height, self.size_limit.0, self.size_limit.1),
            Some(_) => (w, h),
        };
        if upgraded.is_none() && self.upgrade.is_none() && self.encoder.is_some() {
            match self.replace_encoder(frame, size) {
                Ok(idr) => {
                    upgraded = idr;
                    // Still preparing: the running encoder stretches the picture a little longer.
                    if let Some(running) = self.dimensions() { size = running; }
                }
                Err(()) => self.encoder = None,
            }
        }
        let (w, h) = size;
        if self.encoder.is_none() {
            self.replacement = None;
            let bitrate = match self.bitrate_bps {
                Some(rate) => rate,
                None => {
                    // Start from a rate suited to the picture size.
                    let rate = default_bitrate(w, h, self.config.fps);
                    self.bitrate_bps = Some(rate);
                    self.start_bitrate_bps = Some(rate);
                    rate
                }
            };
            self.encoder = Some((self.factory)(self.encoder_config((w, h), bitrate))?);
            self.encoder_pace = self.pace;
            self.started_encoder = true;
            self.force_key = true;
        }
        let Some(encoder) = self.encoder.as_mut() else {
            return Err(ScreenError::FrameTooSmall(frame.width, frame.height));
        };
        if std::mem::take(&mut self.force_key) {
            encoder.force_keyframe();
        }

        let encoded = if let Some(idr) = upgraded {
            idr
        } else {
            match encoder.encode_shared_bgra(frame_pixels(frame, w, h))? {
                EncodeOutcome::Frame(encoded) => encoded,
                EncodeOutcome::Skipped => return Ok(OutgoingVideo::Skipped),
            }
        };

        let frame_id = self.next_frame_id;
        self.next_frame_id = frame_id.wrapping_add(1);
        if encoded.is_keyframe {
            if encoded.data.len() > MAX_SENT_KEYFRAME {
                self.force_key = true;
                return Ok(OutgoingVideo::Dropped);
            }
            let mut header = MediaHeader::new_video_key(
                self.channel_id,
                self.sender_peer_id,
                self.next_sequence(1),
                timestamp,
                frame_id,
                false,
            );
            header.set_screen_epoch(self.epoch);
            return Ok(OutgoingVideo::KeyFrame { header, data: encoded.data });
        }

        // The relay cannot re-fragment. Reserve up to 60 bytes for QUIC headers,
        // authentication and DATAGRAM framing on a viewer's minimum 1200-byte path.
        const RELAY_LIMIT: usize = 1200 - 60;
        let chunk = max_datagram.min(RELAY_LIMIT).saturating_sub(MEDIA_HEADER_SIZE);
        use finch_screen::fragmenter::{append_repair, REPAIR_PREFIX, MIN_REPAIR_FRAGMENTS};
        // Only split pictures benefit from repair. Balance the data blocks
        // so the repair costs 1/N of the picture, even for small deltas.
        let protected = self.config.fps == 60 && chunk > REPAIR_PREFIX
            && encoded.data.len() > chunk * (MIN_REPAIR_FRAGMENTS - 1)
            && encoded.data.len() <= (chunk - REPAIR_PREFIX) * 255;
        let chunk = if protected {
            let count = encoded.data.len().div_ceil(chunk - REPAIR_PREFIX);
            encoded.data.len().div_ceil(count)
        } else {
            chunk
        };
        let packets = slice_p_frame_with_chunk(
            self.channel_id,
            self.sender_peer_id,
            self.sequence,
            frame_id,
            timestamp,
            &encoded.data,
            false,
            chunk,
        );
        match packets {
            Some(mut packets) if !packets.is_empty() => {
                if protected { append_repair(&mut packets); }
                self.sequence = self.sequence.wrapping_add(packets.len() as u16);
                Ok(OutgoingVideo::Delta(packets.into_iter().map(|mut p| {
                    p.header.set_screen_epoch(self.epoch);
                    p.encode()
                }).collect()))
            }
            _ => {
                self.force_key = true;
                Ok(OutgoingVideo::Dropped)
            }
        }
    }

    fn next_sequence(&mut self, used: u16) -> u16 {
        let current = self.sequence;
        self.sequence = self.sequence.wrapping_add(used);
        current
    }
}

/// The picture size sent for a `width`x`height` screen: even, and scaled down (keeping the
/// shape) when it is larger than the encoder supports.
pub fn encoded_size(width: u32, height: u32) -> (u32, u32) {
    encoded_size_within(width, height, MAX_WIDTH, MAX_HEIGHT)
}

/// [`encoded_size`] with the picture limits given: even, shape kept, never larger than the
/// limits, and at least 2 pixels per side for inputs of at least 2 pixels.
pub fn encoded_size_within(width: u32, height: u32, max_width: u32, max_height: u32) -> (u32, u32) {
    if width <= max_width && height <= max_height {
        return (width & !1, height & !1);
    }
    let scale = (f64::from(max_width) / f64::from(width)).min(f64::from(max_height) / f64::from(height));
    let fit = |side: u32, limit: u32| (((f64::from(side) * scale).round() as u32).max(2) & !1).min(limit);
    (fit(width, max_width), fit(height, max_height))
}

/// The picture size a `width`x`height` screen is shared at when the share runs at `fps`.
pub fn share_size(width: u32, height: u32, fps: u8) -> (u32, u32) {
    let (max_width, max_height) = ShareConfig { fps, bitrate_bps: None }.size_limit();
    encoded_size_within(width, height, max_width, max_height)
}

fn frame_pixels(frame: &RawFrame, width: u32, height: u32) -> Bytes {
    match fit_to_bgra(frame, width, height) {
        Cow::Borrowed(_) => frame.data.clone(),
        Cow::Owned(data) => Bytes::from(data),
    }
}

/// Bilinear weights at pixel centers. For reductions of 2x or greater
/// sample both halves of the footprint instead of aliasing a single line.
fn sample_pair(i: usize, src: usize, dst: usize) -> (usize, usize, u32) {
    if src >= dst * 2 {
        return ((4 * i + 1) * src / (4 * dst), (4 * i + 3) * src / (4 * dst), 128);
    }
    let center = ((2 * i + 1) * src * 128 / dst).saturating_sub(128);
    let left = center / 256;
    (left, (left + 1).min(src - 1), (center % 256) as u32)
}

/// Interpolate B/R and G/A in parallel, with a spare byte per channel.
#[inline]
fn blend_bgra(a: u32, b: u32, weight: u32) -> u32 {
    let pair = |x: u32, y: u32| {
        let mask = 0x00ff00ff;
        (((x & mask) * (256 - weight) + (y & mask) * weight + 0x00800080) >> 8) & mask
    };
    pair(a, b) | (pair(a >> 8, b >> 8) << 8)
}

/// Preserve same-size BGRA without allocation and crop only odd edges.
fn fit_to_bgra(frame: &RawFrame, w: u32, h: u32) -> Cow<'_, [u8]> {
    let same_size = (w, h) == (frame.width, frame.height);
    let is_bgra = matches!(frame.format, PixelFormat::Bgra);
    if same_size && is_bgra {
        return Cow::Borrowed(&frame.data[..]);
    }
    if same_size {
        return Cow::Owned(frame.to_bgra());
    }
    // Only an RGBA frame needs its channels swapped; BGRA rows are read in place.
    let bgra: Cow<'_, [u8]> = if is_bgra { Cow::Borrowed(&frame.data[..]) } else { Cow::Owned(frame.to_bgra()) };
    let (src_w, src_h) = (frame.width as usize, frame.height as usize);
    let (w, h) = (w as usize, h as usize);
    // Preserve exact pixels for the one-pixel crop used by H.264.
    if w <= src_w && h <= src_h && src_w - w <= 1 && src_h - h <= 1 {
        let mut out = Vec::with_capacity(w * h * 4);
        for y in 0..h {
            out.extend_from_slice(&bgra[y * src_w * 4..(y * src_w + w) * 4]);
        }
        return Cow::Owned(out);
    }
    let x_map: Vec<_> = (0..w).map(|x| sample_pair(x, src_w, w)).collect();
    let pixels = bgra.as_chunks::<4>().0;
    let mut out = vec![0; w * h * 4];
    // A 1440p or 4K monitor is scaled for every frame, so share the rows between threads.
    let bands = (w * h / (256 * 1024)).clamp(1, 4);
    let rows = h.div_ceil(bands);
    let scale = |first: usize, band: &mut [u8]| {
        for (row, line) in band.chunks_exact_mut(w * 4).enumerate() {
            let (y0, y1, wy) = sample_pair(first + row, src_h, h);
            let top = &pixels[y0 * src_w..][..src_w];
            let bottom = &pixels[y1 * src_w..][..src_w];
            for (&(x0, x1, wx), px) in x_map.iter().zip(line.as_chunks_mut::<4>().0) {
                let sample = |row: &[[u8; 4]]| {
                    blend_bgra(u32::from_le_bytes(row[x0]), u32::from_le_bytes(row[x1]), wx)
                };
                *px = blend_bgra(sample(top), sample(bottom), wy).to_le_bytes();
            }
        }
    };
    std::thread::scope(|scope| {
        let mut parts = out.chunks_mut(rows * w * 4).enumerate();
        let own = parts.next();
        for (i, band) in parts {
            let scale = &scale;
            scope.spawn(move || scale(i * rows, band));
        }
        if let Some((_, band)) = own { scale(0, band); }
    });
    Cow::Owned(out)
}

/// Whether an encoder that re-sends the last frame should do so now: a key frame was requested,
/// or nothing was sent for a second (keeps a still screen visible and viewers in sync).
pub fn resend_last(key_requested: bool, since_last_sent: Duration) -> bool {
    key_requested || since_last_sent >= Duration::from_secs(1)
}

/// Whether a share running above 30 FPS should drop to 30: encoding is too slow for the target
/// over a sustained window, or severely overloaded in an early sample.
fn should_fall_back(target_fps: u8, average_encode: Duration, window: Duration) -> bool {
    target_fps > 30 && ((window >= Duration::from_secs(3) && average_encode > Duration::from_secs_f64(1.0 / f64::from(target_fps)))
        || (window >= Duration::from_millis(400) && average_encode >= Duration::from_millis(45)))
}

const RESOLUTIONS: [(u32, u32); 4] = [(1920, 1080), (1280, 720), (960, 540), (640, 360)];

/// At 30 FPS, trade picture size for cadence when a frame takes longer than its budget.
fn lower_resolution_on_overload(
    (width, height): (u32, u32),
    average_encode: Duration,
    window: Duration,
) -> Option<(u32, u32)> {
    let budget = Duration::from_secs_f64(1.0 / 30.0);
    if window < Duration::from_secs(3) || average_encode <= budget {
        return None;
    }

    let current_pixels = f64::from(width) * f64::from(height);
    let pixel_budget = current_pixels * budget.as_secs_f64() / average_encode.as_secs_f64();
    let mut smallest = None;
    for (max_width, max_height) in RESOLUTIONS {
        let (w, h) = encoded_size_within(width, height, max_width, max_height);
        let pixels = f64::from(w) * f64::from(h);
        if pixels == 0.0 || pixels >= current_pixels {
            continue;
        }
        smallest = Some((max_width, max_height));
        if pixels <= pixel_budget {
            return smallest;
        }
    }
    smallest
}

/// Allow a brief gap between unordered datagrams. While the IDR is in flight,
/// the stream deadline applies instead. Bound both complete and partial frames.
const REORDER_TIMEOUT: Duration = Duration::from_millis(150);
const MAX_PENDING_FRAMES: usize = 64;
const MAX_PENDING_BYTES: usize = 4 * 1024 * 1024;

struct PendingDelta {
    header: MediaHeader,
    since: Instant,
    assembler: FrameAssembler,
    complete: Option<AssembledFrame>,
    bytes: usize,
}

/// Older senders reset frame IDs when recreating the encoder. Their share
/// clock keeps running. Both counters may wrap.
fn newer(a: &MediaHeader, b: &MediaHeader) -> bool {
    if a.timestamp == b.timestamp {
        a.frame_id.wrapping_sub(b.frame_id) as i16 > 0
    } else {
        a.timestamp.wrapping_sub(b.timestamp) as i32 > 0
    }
}

#[derive(Default)]
pub struct ViewerStats {
    pub frames: u32,
    pub bytes: usize,
    pub dropped_frames: u32,
    pub keyframe_requests: u32,
}

/// QUIC streams and datagrams can overtake each other. Only release a contiguous
/// chain to the decoder and allow an IDR to supersede older pending frames.
#[derive(Default)]
pub struct ScreenViewer {
    epoch: Option<u8>,
    gap: bool,
    pending: HashMap<u16, PendingDelta>,
    last: Option<MediaHeader>,
    synced: bool,
    last_request: Option<Instant>,
    stream: Option<(MediaHeader, Instant)>,
    stats: ViewerStats,
    health: Option<HealthWindow>,
    congested: bool,
    /// Windows in a row that lost a good part of the pictures.
    poor_windows: u32,
    /// Pictures counted as dropped since the last one shown.
    discarded: u32,
    /// When any media of the share last arrived.
    last_media: Option<Instant>,
}

/// Frames the sender produced against frames that could be shown.
///
/// On an overloaded link periodic key frames may all arrive while most deltas between them are
/// discarded. Each key frame closes the gap, so gaps alone never report such a slide show.
struct HealthWindow {
    since: Instant,
    first_id: u16,
    released: u32,
}

const HEALTH_WINDOW: Duration = Duration::from_secs(1);
/// Fewer missing frames than this in a window are ordinary packet loss.
const CONGESTED_MISSING: u32 = 12;
/// A sharer repeats a still picture every second, so this long without any means a dead path.
const SILENT_PATH: Duration = Duration::from_millis(2_500);
/// Pictures completed after a missing one that prove it lost rather than late.
const OVERTAKEN: usize = 3;

impl ScreenViewer {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn expect_epoch(&mut self, epoch: u8) {
        if self.epoch != Some(epoch) {
            *self = Self { epoch: Some(epoch), ..Self::default() };
        }
    }

    /// Whether this media belongs to the share the receiver is prepared to watch.
    pub fn accepts_epoch(&self, header: &MediaHeader) -> bool {
        self.epoch.is_none_or(|epoch| header.screen_epoch() == epoch)
    }

    /// Start over from the next key frame. Returns whether the network, not the player, is
    /// behind the interruption.
    pub fn reset_decoder(&mut self) -> bool {
        let network = self.has_network_gap();
        self.lose_sync();
        self.gap = false;
        self.health = None;
        self.congested = false;
        self.poor_windows = 0;
        network
    }

    pub fn has_network_gap(&self) -> bool { self.gap || self.congested }

    /// Later pictures are complete while the next one lacks a part. It is lost, not late. A
    /// picture without any part may be a key frame, which travels separately and takes longer.
    fn is_overtaken(&self, now: Instant) -> bool {
        self.last.is_some_and(|last| {
            self.pending.get(&last.frame_id.wrapping_add(1)).is_some_and(|next| {
                next.complete.is_none() && now.duration_since(next.since) >= REORDER_TIMEOUT / 3
            })
        }) && self.pending.values().filter(|entry| entry.complete.is_some()).count() >= OVERTAKEN
    }

    pub fn take_stats(&mut self) -> ViewerStats {
        std::mem::take(&mut self.stats)
    }

    pub fn take_keyframe_request(&mut self, now: Instant) -> bool {
        let gap = self.has_network_gap() || self.is_overtaken(now);
        let retry = if gap { Duration::from_millis(525) } else { KEYFRAME_REQUEST_INTERVAL };
        if !gap && (self.synced || self.stream.is_some())
            || self.last_request.is_some_and(|at| now.duration_since(at) < retry)
        {
            return false;
        }
        self.last_request = Some(now);
        self.stats.keyframe_requests += 1;
        true
    }

    fn accepts_key(&self, header: &MediaHeader) -> bool {
        self.accepts_epoch(header) && self.last.is_none_or(|last| newer(header, &last))
    }

    pub fn keyframe_stream_started(&mut self, header: &MediaHeader, now: Instant) {
        if self.accepts_key(header) && self.stream.is_none_or(|(key, _)| newer(header, &key)) {
            // A train of unfinished headers is not playback progress.
            let since = self.stream.map_or(now, |(_, since)| since);
            self.stream = Some((*header, since));
        }
    }

    pub fn on_keyframe(&mut self, header: &MediaHeader, data: Bytes, now: Instant) -> Vec<AssembledFrame> {
        if !self.accepts_key(header) {
            return Vec::new();
        }
        // A later stream may still be in flight. Its header must not stall a completed IDR.
        self.last_media = Some(now);
        if let Some(last) = self.last {
            // Pictures that never arrived at all leave no trace but the jump in the numbers.
            let skipped = header.frame_id.wrapping_sub(last.frame_id).saturating_sub(1);
            if skipped <= 1_000 {
                self.stats.dropped_frames += u32::from(skipped).saturating_sub(self.discarded);
            }
        } else {
            self.stats.dropped_frames += self.pending.values().filter(|d| !newer(&d.header, header)).count() as u32;
        }
        self.discarded = 0;
        self.stream = self.stream.filter(|(key, _)| newer(key, header))
            .map(|(key, _)| (key, now));
        self.gap = false;
        self.synced = true;
        self.last = Some(*header);
        self.pending.retain(|_, entry| {
            entry.since = now;
            newer(&entry.header, header)
        });
        let mut frames = vec![AssembledFrame {
            frame_id: header.frame_id,
            is_keyframe: true,
            timestamp: header.timestamp,
            data,
        }];
        self.drain(&mut frames);
        frames
    }

    pub fn on_delta_fragment(&mut self, header: &MediaHeader, payload: Bytes, now: Instant) -> Vec<AssembledFrame> {
        let mut frames = Vec::new();
        if !self.accepts_epoch(header) || payload.is_empty()
            || (header.fragment_index >= header.total_fragments && !finch_screen::fragmenter::is_repair(header, &payload))
            || self.last.is_some_and(|last| !newer(header, &last))
        {
            return frames;
        }
        self.last_media = Some(now);
        let id = header.frame_id;
        if (self.pending.len() >= MAX_PENDING_FRAMES && !self.pending.contains_key(&id))
            || self.pending.values().map(|d| d.bytes).sum::<usize>() + payload.len() > MAX_PENDING_BYTES
        {
            self.lose_sync();
            return frames;
        }
        let entry = self.pending.entry(id).or_insert_with(|| PendingDelta {
            header: *header,
            since: now,
            assembler: FrameAssembler::new(),
            complete: None,
            bytes: 0,
        });
        if entry.complete.is_some() || entry.header.timestamp != header.timestamp
            || entry.header.total_fragments != header.total_fragments
        {
            return frames;
        }
        entry.bytes += payload.len();
        entry.complete = entry.assembler.push_fragment(header, payload, now);
        if entry.complete.is_some() && self.synced {
            self.drain(&mut frames);
        }
        frames
    }

    fn drain(&mut self, frames: &mut Vec<AssembledFrame>) {
        while let Some(last) = self.last {
            let expected = last.frame_id.wrapping_add(1);
            let Some(entry) = self.pending.get_mut(&expected) else { break };
            let Some(frame) = entry.complete.take() else { break };
            self.last = Some(entry.header);
            self.pending.remove(&expected);
            frames.push(frame);
        }
        if self.pending.is_empty() { self.gap = false; }
        self.stats.frames += frames.len() as u32;
        if let Some(health) = self.health.as_mut() { health.released += frames.len() as u32; }
        self.stats.bytes += frames.iter().map(|frame| frame.data.len()).sum::<usize>();
    }

    fn update_health(&mut self, now: Instant) {
        let Some(last_id) = self.last.map(|last| last.frame_id) else { return };
        if let Some(health) = &self.health {
            if now.duration_since(health.since) < HEALTH_WINDOW { return; }
            let sent = u32::from(last_id.wrapping_sub(health.first_id));
            // Older senders restart their frame IDs; such a window says nothing.
            let missing = if sent <= 1_000 { sent.saturating_sub(health.released) } else { 0 };
            let poor = missing >= CONGESTED_MISSING && missing * 5 >= sent;
            self.poor_windows = if poor { self.poor_windows + 1 } else { 0 };
            // Mostly losses at once, or a steady loss that single repairs do not cure.
            self.congested = (poor && missing > health.released) || self.poor_windows >= 3;
        }
        self.health = Some(HealthWindow { since: now, first_id: last_id, released: 0 });
    }

    pub fn tick(&mut self, now: Instant) {
        self.update_health(now);
        if self.synced && self.last_media.is_some_and(|at| now.duration_since(at) >= SILENT_PATH) {
            self.gap = true;
        }
        if let Some((_, started)) = self.stream {
            let age = now.duration_since(started);
            if age >= KEYFRAME_STREAM_TIMEOUT {
                self.lose_sync();
            } else if age >= Duration::from_millis(400) {
                // Preserve the chain for a late IDR, but tell the sender now.
                self.gap = true;
            }
            return;
        }
        let Some(oldest) = self.pending.values().map(|entry| entry.since).min() else { return };
        let age = now.duration_since(oldest);
        if (age >= Duration::from_millis(450) && self.last.is_some()) || age >= KEYFRAME_STREAM_TIMEOUT {
            self.lose_sync();
        } else if age >= REORDER_TIMEOUT {
            // Request a replacement, but keep the chain in case a relay is
            // still reading the original IDR and has not forwarded its header.
            // A saturated downlink may not deliver even the first stream
            // header, although its dependent delta packets keep arriving.
            self.gap = self.last.is_some() || age >= Duration::from_millis(400);
        }
    }

    fn lose_sync(&mut self) {
        // A stalled key stream or a full reorder queue can happen before the
        // first IDR. Signal congestion even when there is no previous frame.
        self.gap = true;
        self.stats.dropped_frames += self.pending.len() as u32;
        // The next key frame adds the ones of which nothing had arrived.
        self.discarded += self.pending.len() as u32;
        self.synced = false;
        self.stream = None;
        self.pending.clear();
    }
}

// ---- sending side driver --------------------------------------------------------------------

/// Where frames come from: a monitor, a window, or (in tests) a generator.
/// What a frame source returned this time.
pub enum FramePoll {
    Frame(RawFrame),
    /// Nothing new since the last call (a still screen); not a failure.
    Idle,
    Failed(String),
    /// The source ended permanently, for example when a WGC target closes.
    Closed(String),
}

pub trait FrameSource: Send + 'static {
    fn set_capture_fps(&mut self, _fps: u8) {}
    /// Set once for the first picture after a capture restart.
    fn take_discontinuity(&mut self) -> bool { false }
    fn next_frame(&mut self) -> Result<RawFrame, String>;

    /// Like `next_frame`, but a source may report that nothing changed since the last call.
    fn poll_frame(&mut self) -> FramePoll {
        match self.next_frame() {
            Ok(frame) => FramePoll::Frame(frame),
            Err(e) => FramePoll::Failed(e),
        }
    }
}

/// What a running share reports every two seconds.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ShareStats {
    pub captured_fps: f32,
    pub fresh_frames: u32,
    pub attempted_frames: u32,
    pub skipped_frames: u32,
    pub encoded_fps: f32,
    pub dropped_frames: u32,
    pub width: u32,
    pub height: u32,
    pub target_bitrate_kbps: u32,
    pub sent_fps: f32,
    /// Average time to fit, convert and encode one frame.
    pub encode_ms: f32,
    /// Video payload queued for transmission, in kilobits per second.
    pub bitrate_kbps: u32,
    /// Current capture rate, including temporary throttling and recovery.
    pub target_fps: u8,
    /// Captured pictures replaced by a newer one before the encoder was free.
    pub replaced_frames: u32,
    /// Somebody watches. Without viewers no video is sent.
    pub watched: bool,
    pub picture: PictureState,
}

/// What the capture delivers, so a share that shows nothing useful does not look healthy.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PictureState {
    /// Nothing has been captured yet.
    #[default]
    Waiting,
    /// Every picture has been black for a while.
    Black,
    Live,
}

/// Optional callbacks of a share; both run on the encoder thread and must return quickly.
#[derive(Default)]
pub struct ShareHooks {
    pub epoch: u8,
    pub on_stats: Option<Box<dyn Fn(ShareStats) + Send>>,
    pub on_fps_fallback: Option<Box<dyn Fn(u8) + Send>>,
}

/// Encoder work per useful picture. Repeats of a stationary screen are not motion.
#[derive(Default, Debug)]
struct EncodeLoad {
    fresh: u32,
    attempts: u32,
    skipped: u32,
    total: Duration,
}

impl EncodeLoad {
    // React early to sustained encoder saturation or frequent skips.
    // Sparse frames from a quiet desktop are not evidence of overload.
    fn ready(&self, span: Duration) -> bool {
        let heavy = self.fresh >= 3 && self.total >= span.mul_f32(0.65)
            && self.cost(30) >= Duration::from_millis(45);
        let skipping = self.fresh >= 9 && self.skipped * 3 >= self.attempts * 2;
        span >= Duration::from_secs(3) || (span >= Duration::from_millis(400) && (heavy || skipping))
    }

    fn resize(&self, dimensions: (u32, u32), span: Duration) -> Option<(u32, u32)> {
        if !self.ready(span) { return None; }
        if span < Duration::from_secs(3) {
            let (w,h) = dimensions;
            return RESOLUTIONS.into_iter().find(|&(mw,mh)| w > mw || h > mh);
        }
        lower_resolution_on_overload(dimensions, self.cost(30), span)
    }

    /// Moderate overload already self-paces the single encoder thread.
    /// A 20 ms encode should deliver about 50 FPS, not get pinned to 30.
    fn pace(&self, requested: u8, current: u8, span: Duration) -> u8 {
        if requested != 60 || self.fresh < 3 { return current; }
        let cost = self.cost(current);
        if current > 30 && cost >= Duration::from_millis(30)
            && should_fall_back(current, cost, span)
        {
            return 30;
        }
        if current == 30 && span >= Duration::from_secs(3) && self.fresh >= 30
            && self.skipped * 10 < self.attempts && cost <= Duration::from_millis(18)
        {
            return requested;
        }
        current
    }

    fn motion_limit(&self, dimensions: (u32, u32)) -> Option<(u32, u32)> {
        let skip_percent = if dimensions.0 <= 960 && dimensions.1 <= 540 { 40 } else { 25 };
        if self.fresh < 9 || self.skipped * 100 < self.attempts * skip_percent {
            return None;
        }
        // OpenH264 may skip frames to meet its bit budget even with CPU
        // headroom. Try fewer pixels at the same bitrate before halving FPS.
        RESOLUTIONS.into_iter().find(|&(w,h)| dimensions.0 > w || dimensions.1 > h)
    }

    fn cost(&self, fps: u8) -> Duration {
        if self.fresh == 0 { return Duration::ZERO; }
        let produced = (self.attempts - self.skipped).max(1);
        let work = self.total / produced;
        if self.fresh >= 6 && self.skipped * 4 >= self.attempts {
            // Rate control can drop almost all pictures while CPU time stays low.
            let period = Duration::from_secs_f64(1.0 / f64::from(fps.max(1)));
            return work.max(period * self.attempts / produced);
        }
        work
    }
}

/// Counts of one reporting window.
#[derive(Debug, Default)]
struct StatsWindow {
    fresh: u32,
    attempted: u32,
    encoded: u32,
    skipped: u32,
    sent: u32,
    dropped: u32,
    dimensions: (u32, u32),
    target_bitrate_kbps: u32,
    sent_bytes: usize,
    encode_total: Duration,
    replaced: u32,
    watched: bool,
    picture: PictureState,
}

impl StatsWindow {
    fn record_key_result(&mut self, result: Result<usize, ()>) {
        match result {
            Ok(bytes) => {
                self.sent += 1;
                self.sent_bytes += bytes;
            }
            Err(()) => self.dropped += 1,
        }
    }

    fn record_encoded(&mut self, encode_time: Duration) {
        self.encoded += 1;
        self.encode_total += encode_time;
    }

    /// Turn the window into stats and start a new window.
    fn take(&mut self, captured: u32, elapsed: Duration, target_fps: u8) -> ShareStats {
        let secs = elapsed.as_secs_f32();
        let per_second = |count: u32| if secs > 0.0 { count as f32 / secs } else { 0.0 };
        let encode_ms = if self.encoded > 0 {
            self.encode_total.as_secs_f32() * 1000.0 / self.encoded as f32
        } else {
            0.0
        };
        let stats = ShareStats {
            captured_fps: per_second(captured),
            encoded_fps: per_second(self.encoded),
            fresh_frames: self.fresh,
            attempted_frames: self.attempted,
            skipped_frames: self.skipped,
            sent_fps: per_second(self.sent),
            dropped_frames: self.dropped,
            width: self.dimensions.0,
            height: self.dimensions.1,
            target_bitrate_kbps: self.target_bitrate_kbps,
            encode_ms,
            bitrate_kbps: if secs > 0.0 {
                (self.sent_bytes as f32 * 8.0 / secs / 1000.0).round() as u32
            } else {
                0
            },
            target_fps,
            replaced_frames: self.replaced,
            watched: self.watched,
            picture: self.picture,
        };
        *self = Self::default();
        stats
    }
}

/// Captures a whole monitor.
pub struct MonitorSource(pub usize);

impl FrameSource for MonitorSource {
    fn next_frame(&mut self) -> Result<RawFrame, String> {
        finch_screen::capture_monitor(self.0).map_err(|e| e.to_string())
    }
}

/// Captures one window.
pub struct WindowSource(pub u32);

impl FrameSource for WindowSource {
    fn next_frame(&mut self) -> Result<RawFrame, String> {
        finch_screen::capture_window(self.0).map_err(|e| e.to_string())
    }
}

/// What a capture session showed while its first picture was awaited.
pub enum FirstFrame {
    Frame(RawFrame),
    /// The session runs but has no picture yet (a minimized window, a still screen).
    NotYet,
    /// The session ended before it produced a picture.
    Closed,
}

/// Captures a monitor or a window through a Windows Graphics Capture session: frames arrive as
/// the picture changes, so a still screen (or a minimized window) is idle, not failing.
#[cfg(windows)]
pub struct WgcSource {
    capture: finch_screen::WgcCapture,
    native_fps: u8,
    /// The frame `next_frame` handed out to measure the picture: the share starts with it, because a
    /// still screen sends no second one.
    primed: Option<RawFrame>,
}

#[cfg(windows)]
impl WgcSource {
    /// How long the first frame may take before the session counts as not working.
    const FIRST_FRAME: Duration = Duration::from_secs(2);
    /// How long one poll waits for a new frame.
    const POLL: Duration = Duration::from_millis(100);

    /// Waits up to `wait` for the first picture. The frame is kept, so the share starts with it.
    pub fn first_frame(&mut self, wait: Duration) -> FirstFrame {
        match self.capture.take_frame(wait) {
            Some(frame) => {
                self.primed = Some(frame.clone());
                FirstFrame::Frame(frame)
            }
            None if self.capture.is_closed() => FirstFrame::Closed,
            None => FirstFrame::NotYet,
        }
    }

    /// A session that delivers at most `fps` frames per second.
    pub fn monitor(id: u32, fps: u8) -> Result<Self, String> {
        Self::start(finch_screen::WgcTarget::Monitor(id), fps)
    }

    /// A session that delivers at most `fps` frames per second.
    pub fn window(id: u32, fps: u8) -> Result<Self, String> {
        Self::start(finch_screen::WgcTarget::Window(id), fps)
    }

    fn start(target: finch_screen::WgcTarget, fps: u8) -> Result<Self, String> {
        let capture = finch_screen::WgcCapture::start(target, fps).map_err(|e| e.to_string())?;
        Ok(Self { capture, native_fps: fps, primed: None })
    }
}

#[cfg(windows)]
impl FrameSource for WgcSource {
    fn set_capture_fps(&mut self, fps: u8) {
        self.capture.limit_fps(if fps < self.native_fps { fps } else { 0 });
    }
    fn next_frame(&mut self) -> Result<RawFrame, String> {
        let frame = self.capture.take_frame(Self::FIRST_FRAME).ok_or_else(|| "Windows Graphics Capture delivered no picture".to_string())?;
        self.primed = Some(frame.clone());
        Ok(frame)
    }

    fn poll_frame(&mut self) -> FramePoll {
        if let Some(frame) = self.primed.take() {
            return FramePoll::Frame(frame);
        }
        match self.capture.take_frame(Self::POLL) {
            Some(frame) => FramePoll::Frame(frame),
            None if self.capture.is_closed() => FramePoll::Closed("the shared screen or window is gone".to_string()),
            None => FramePoll::Idle,
        }
    }
}

/// Consecutive capture failures (window closed, display off) before the share ends. A minimized window
/// is not a failure: a Windows Graphics Capture session just stays idle until the window is restored.
const MAX_CAPTURE_FAILURES: u32 = 900;

// Time spent inside an encoder (especially FFmpeg startup) is not capture idle time.
struct CaptureClock(Instant);

impl CaptureClock {
    fn finish(&mut self, fresh: bool, now: Instant) {
        if fresh { self.0 = now; }
    }

    fn needs_restart(&self, now: Instant, fresh: bool, requested: bool) -> bool {
        // Still pictures retain their reference chain. A joining viewer on an idle
        // source cannot wait many seconds for the periodic IDR at one frame/s.
        requested && !fresh && now.duration_since(self.0) >= Duration::from_millis(120)
    }
}

// Keep the phase after small scheduling overruns. After a long stall there
// is no backlog to drain: capture retains just the newest picture.
fn next_encode_deadline(next: Instant, now: Instant, interval: Duration) -> Instant {
    let due = next + interval;
    if now.saturating_duration_since(due) >= interval { now } else { due }
}

/// How many bytes may wait for the uplink with a picture of a share at `rate`: about 120 ms of it.
/// Older video is of no use. Beyond its buffer Quinn makes room by discarding the oldest datagrams,
/// which would include the voice of the person who shares.
fn queue_limit(rate: u32) -> usize {
    (rate as usize / 8 * 12 / 100).clamp(48 * 1024, crate::tofu::DATAGRAM_SEND_BUFFER - 32 * 1024)
}
/// How often the server is asked whether anybody watches: seldom while somebody does, because it
/// then briefly keeps a place for the body of the key frame.
const PROBE_INTERVAL: Duration = Duration::from_secs(2);
const PROBE_INTERVAL_WATCHED: Duration = Duration::from_secs(6);
/// Pictures must be black for this long before the sharer is told.
const BLACK_FOR: Duration = Duration::from_secs(3);

/// Whether a sparse grid of samples is black, ignoring alpha.
fn is_black(frame: &RawFrame) -> bool {
    let (w, h) = (frame.width as usize, frame.height as usize);
    w > 0 && h > 0 && (0..16).all(|y| (0..24).all(|x| {
        let offset = 4 * ((2 * y + 1) * h / 32 * w + (2 * x + 1) * w / 48);
        frame.data.get(offset..offset + 3).is_some_and(|p| p.iter().all(|&c| c <= 3))
    }))
}

/// Whether anybody receives the share, judged by what the server does with its key frames: it
/// refuses one that nobody watches, and a viewer asks for one as soon as it subscribes.
struct Audience {
    watched: AtomicBool,
    requests: AtomicU32,
}

impl Audience {
    fn requested(&self) {
        self.requests.fetch_add(1, Ordering::SeqCst);
        self.watched.store(true, Ordering::SeqCst);
    }

    fn answered(&self, refused: bool, requests: u32) {
        if !refused {
            self.watched.store(true, Ordering::SeqCst);
        } else if self.requests.load(Ordering::SeqCst) == requests {
            self.watched.store(false, Ordering::SeqCst);
            // A request may have slipped in between the two lines above.
            if self.requests.load(Ordering::SeqCst) != requests { self.watched.store(true, Ordering::SeqCst); }
        }
    }
}

/// Reports the end of a share exactly once, also when its thread panics or never starts.
struct EndGuard {
    stop: Arc<AtomicBool>,
    on_end: Option<Box<dyn FnOnce(String) + Send>>,
}

impl EndGuard {
    fn end(&mut self, reason: String) {
        // Not after `stop`: whoever called it knows.
        if let Some(on_end) = self.on_end.take()
            && !self.stop.swap(true, Ordering::SeqCst)
        {
            on_end(reason);
        }
    }
}

impl Drop for EndGuard {
    fn drop(&mut self) {
        self.end("internal error".into());
    }
}

/// The newest captured frame, handed from the capture thread to the encoder thread.
#[derive(Default)]
struct FrameSlot {
    discontinuity: bool,
    frame: Option<RawFrame>,
    /// Set by the capture thread when it gave up.
    failed: Option<String>,
    /// Pictures the encoder never saw.
    replaced: u32,
}

type SharedSlot = Arc<(Mutex<FrameSlot>, Condvar)>;

/// Wakes the encoder thread with a reason when the capture thread ends in any way.
struct CaptureGuard {
    slot: SharedSlot,
    reason: Option<String>,
}

impl CaptureGuard {
    // Takes the whole guard, so a closure using it owns it until the thread ends.
    fn finish(mut self, reason: String) {
        self.reason = Some(reason);
    }
}

impl Drop for CaptureGuard {
    fn drop(&mut self) {
        let reason = self.reason.take().unwrap_or_else(|| "screen capture failed".into());
        self.slot.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner).failed = Some(reason);
        self.slot.1.notify_all();
    }
}

/// A running screen share: one thread captures, another encodes and sends.
///
/// Capture and encoding overlap, and the encoder always takes the newest frame, so a slow
/// encoder drops frames instead of falling behind.
pub struct ScreenSharer {
    stop: Arc<AtomicBool>,
    keyframe: Arc<AtomicBool>,
    loss: Arc<AtomicBool>,
    audience: Arc<Audience>,
    slot: SharedSlot,
    /// The encoder thread and the capture thread, in this order.
    threads: Vec<std::thread::JoinHandle<()>>,
}

/// How long [`ScreenSharer::stop`] waits for a source that does not return, such as a snapshot of
/// a window whose program hangs. Its picture cannot reach anybody any more.
const CAPTURE_STOP_WAIT: Duration = Duration::from_millis(500);

impl ScreenSharer {
    /// Start sharing on `connection`. `on_end` runs (on the encoder thread) with the reason if
    /// the share ends by itself - capture keeps failing, the connection is gone - but not after
    /// [`stop`](Self::stop).
    pub fn start(
        connection: quinn::Connection,
        runtime: tokio::runtime::Handle,
        channel_id: u32,
        sender_peer_id: u32,
        config: ShareConfig,
        source: Box<dyn FrameSource>,
        on_end: impl FnOnce(String) + Send + 'static,
    ) -> Self {
        Self::start_with_hooks(
            connection,
            runtime,
            channel_id,
            sender_peer_id,
            config,
            source,
            ShareHooks::default(),
            on_end,
        )
    }

    /// [`start`](Self::start) with callbacks for statistics and capture rate changes.
    #[allow(clippy::too_many_arguments)]
    pub fn start_with_hooks(
        connection: quinn::Connection,
        runtime: tokio::runtime::Handle,
        channel_id: u32,
        sender_peer_id: u32,
        config: ShareConfig,
        mut source: Box<dyn FrameSource>,
        hooks: ShareHooks,
        on_end: impl FnOnce(String) + Send + 'static,
    ) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let keyframe = Arc::new(AtomicBool::new(true));
        let loss = Arc::new(AtomicBool::new(false));
        let audience = Arc::new(Audience { watched: AtomicBool::new(true), requests: AtomicU32::new(0) });
        let slot: SharedSlot = Arc::new((Mutex::new(FrameSlot::default()), Condvar::new()));
        let mut threads = Vec::new();
        let mut ended = EndGuard { stop: stop.clone(), on_end: Some(Box::new(on_end)) };
        // Frames captured so far (counted by the capture thread, read by the encoder for stats).
        let captured = Arc::new(AtomicU32::new(0));
        let capture_rate = Arc::new(std::sync::atomic::AtomicU8::new(config.fps));
        let requested_rate = capture_rate.clone();

        // Capture thread: as fast as the source delivers, keeping only the newest frame.
        let (capture_stop, capture_slot, capture_count) = (stop.clone(), slot.clone(), captured.clone());
        let capture_guard = CaptureGuard { slot: slot.clone(), reason: None };
        // A thread that cannot start drops its closure, and with it the guard that ends the share.
        let capture = std::thread::Builder::new()
                .name("screen-capture".into())
                .spawn(move || {
                    let mut active_rate = config.fps;
                    let mut failures = 0u32;
                    let reason = loop {
                        if capture_stop.load(Ordering::Relaxed) {
                            return;
                        }
                        let fps = requested_rate.load(Ordering::Relaxed);
                        if active_rate != fps {
                            source.set_capture_fps(fps);
                            active_rate = fps;
                        }
                        match source.poll_frame() {
                            FramePoll::Idle => {
                                // Nothing new (a still screen): the source has waited already, and this is no failure.
                            }
                            FramePoll::Frame(frame) => {
                                failures = 0;
                                capture_count.fetch_add(1, Ordering::Relaxed);
                                if let Ok(mut guard) = capture_slot.0.lock() {
                                    guard.discontinuity |= source.take_discontinuity();
                                    guard.replaced += u32::from(guard.frame.replace(frame).is_some());
                                }
                                capture_slot.1.notify_one();
                            }
                            FramePoll::Closed(reason) => break reason,
                            FramePoll::Failed(e) => {
                                failures += 1;
                                if failures >= MAX_CAPTURE_FAILURES {
                                    break format!("screen capture keeps failing: {e}");
                                }
                                std::thread::sleep(Duration::from_millis(33));
                            }
                        }
                    };
                    capture_guard.finish(reason);
                })
                .ok();

        // Encoder thread: paced to the frame rate.
        let (stop_flag, key_flag, loss_flag) = (stop.clone(), keyframe.clone(), loss.clone());
        let (slot_in, viewers) = (slot.clone(), audience.clone());
        threads.extend(
            std::thread::Builder::new()
                .name("screen-encode".into())
                .spawn(move || {
                    let slot = slot_in;
                    let mut packetizer = ScreenPacketizer::with_encoder_factory(
                        config,
                        channel_id,
                        sender_peer_id,
                        Box::new(finch_screen::hw_encoder::preferred_encoder),
                    );
                    packetizer.epoch = hooks.epoch;
                    let mut hardware_ready = finch_screen::hw_encoder::hardware_ready();
                    let mut target_fps = config.fps.max(1);
                    let mut interval = Duration::from_secs_f64(1.0 / f64::from(target_fps));
                    let started = Instant::now();
                    // Pacing by absolute deadlines, so the work of one tick does not shift the next.
                    let mut next = Instant::now();
                    let mut last_frame: Option<RawFrame> = None;
                    let mut last_sent = Instant::now();
                    // Distinguish a viewer joining a still share from a moving stream.
                    let mut capture_clock = CaptureClock(Instant::now());
                    let mut stats = StatsWindow::default();
                    let mut stats_since = Instant::now();
                    let mut log_since = Instant::now();
                    // Track encoding cost separately from the reported frame and bitrate statistics.
                    let mut load = EncodeLoad::default();
                    let (key_done, writes) = std::sync::mpsc::channel::<Result<usize, ()>>();
                    // Deltas are useless to viewers from a discarded one to the next key frame.
                    let mut broken = false;
                    let mut last_probe = Instant::now();
                    let mut had_viewers = false;
                    let mut black_since: Option<Instant> = None;
                    let quality_cuts = tokio::sync::watch::Sender::new(0u32);
                    let mut fallback_since = Instant::now();
                    let reason = loop {
                        if stop_flag.load(Ordering::Relaxed) {
                            return;
                        }
                        // Capture and encoding run on independent clocks. If the next picture
                        // is a few milliseconds late, wake on its arrival within this period.
                        let (fresh, discontinuity) = {
                            let Ok(mut guard) = slot.0.lock() else {
                                break "internal error".to_string();
                            };
                            if last_frame.is_none() {
                                while guard.frame.is_none() && guard.failed.is_none() {
                                    if stop_flag.load(Ordering::Relaxed) {
                                        return;
                                    }
                                    // Say that nothing has been captured yet instead of staying silent.
                                    if stats_since.elapsed() >= Duration::from_secs(2) {
                                        let waited = std::mem::replace(&mut stats_since, Instant::now()).elapsed();
                                        if let Some(on_stats) = &hooks.on_stats {
                                            on_stats(StatsWindow::default().take(0, waited, target_fps));
                                        }
                                    }
                                    guard = match slot.1.wait_timeout(guard, Duration::from_millis(100)) {
                                        Ok((guard, _)) => guard,
                                        Err(_) => return,
                                    };
                                }
                            } else if guard.frame.is_none() && !key_flag.load(Ordering::Relaxed) {
                                let remaining = (next + interval).saturating_duration_since(Instant::now());
                                guard = match slot.1.wait_timeout_while(guard, remaining, |slot| {
                                    slot.frame.is_none() && slot.failed.is_none()
                                }) {
                                    Ok((guard, _)) => guard,
                                    Err(_) => return,
                                };
                            }
                            stats.replaced += std::mem::take(&mut guard.replaced);
                            match guard.frame.take() {
                                Some(frame) => (Some(frame), std::mem::take(&mut guard.discontinuity)),
                                None => match guard.failed.take() {
                                    Some(reason) => break reason,
                                    None => (None, false),
                                },
                            }
                        };
                        for result in writes.try_iter() {
                            if result.is_err() {
                                key_flag.store(true, Ordering::Relaxed);
                                // Not delivered within its deadline: the uplink is behind.
                                packetizer.report_loss(started.elapsed().as_millis() as u32);
                            }
                            stats.record_key_result(result);
                        }
                        let key_requested = key_flag.swap(false, Ordering::Relaxed);
                        let send = fresh.is_some() || resend_last(key_requested, last_sent.elapsed());
                        let changed = fresh.is_some();
                        if changed {
                            stats.fresh += 1;
                            load.fresh += 1;
                        }
                        if let Some(frame) = fresh {
                            if is_black(&frame) { black_since.get_or_insert_with(Instant::now); } else { black_since = None; }
                            last_frame = Some(frame);
                        }
                        let to_send = if send { last_frame.as_ref() } else { None };
                        if let Some(frame) = to_send {
                            let restart = discontinuity || capture_clock.needs_restart(Instant::now(), changed, key_requested);
                            if restart {
                                packetizer.request_keyframe();
                            } else if key_requested && let Some(encoder) = packetizer.encoder.as_mut() {
                                encoder.request_refresh();
                            }
                            let Some(max_datagram) = connection.max_datagram_size() else {
                                break "the connection does not support datagrams".to_string();
                            };
                            let timestamp = started.elapsed().as_millis() as u32;
                            let has_viewers = viewers.watched.load(Ordering::SeqCst);
                            if has_viewers && !had_viewers { packetizer.audience_joined(timestamp); }
                            had_viewers = has_viewers;
                            if loss_flag.swap(false, Ordering::Relaxed) {
                                let before = packetizer.bitrate_bps();
                                packetizer.report_viewer_loss(timestamp);
                                if packetizer.bitrate_bps() < before {
                                    // The replacement encoder starts with its own key frame.
                                    quality_cuts.send_modify(|cuts| *cuts = cuts.wrapping_add(1));
                                }
                            }
                            // If the first download completed mid-share, switch on a frame
                            // boundary. Preserve the stream epoch, frame IDs and network budget.
                            if !hardware_ready && finch_screen::hw_encoder::hardware_ready() {
                                hardware_ready = true;
                                packetizer.encoder = None;
                                load = EncodeLoad::default();
                                fallback_since = Instant::now();
                            }
                            let encode_start = Instant::now();
                            let outcome = packetizer.push_frame(frame, timestamp, max_datagram);
                            let encode_time = encode_start.elapsed();
                            capture_clock.finish(changed, Instant::now());
                            // A cold GPU worker can take hundreds of milliseconds. Its
                            // first IDR is not representative of steady encoding cost.
                            if !(packetizer.started_encoder || restart) || !matches!(outcome, Ok(OutgoingVideo::KeyFrame { .. })) {
                                load.total += encode_time;
                            }
                            load.attempts += 1;
                            stats.attempted += 1;
                            if !matches!(outcome, Ok(OutgoingVideo::Skipped) | Err(_)) {
                                stats.record_encoded(encode_time);
                            }
                            match outcome {
                                // Nobody watches. The next viewer asks for a key frame of its own.
                                Ok(OutgoingVideo::KeyFrame { .. } | OutgoingVideo::Delta(_)) if !has_viewers => {
                                    last_sent = Instant::now();
                                }
                                Ok(OutgoingVideo::KeyFrame { header, data }) => {
                                    let done = key_done.clone();
                                    broken = false;
                                    last_sent = Instant::now();
                                    let (audience, requests) = (viewers.clone(), viewers.requests.load(Ordering::SeqCst));
                                    let connection = connection.clone();
                                    let obsolete = quality_cuts.subscribe();
                                    runtime.spawn(async move {
                                        let len = data.len();
                                        let sent = crate::session::send_live_keyframe(&connection, &header, data, obsolete).await;
                                        if matches!(sent, LiveKeyframe::Done | LiveKeyframe::Refused) {
                                            audience.answered(sent == LiveKeyframe::Refused, requests);
                                        }
                                        let _ = match sent {
                                            LiveKeyframe::Done => done.send(Ok(len)),
                                            // Nobody needs it: neither traffic nor a loss.
                                            LiveKeyframe::Refused => Ok(()),
                                            LiveKeyframe::Lost => done.send(Err(())),
                                            // Its replacement is already on the way; do not ask for another.
                                            LiveKeyframe::Superseded => Ok(()),
                                        };
                                    });
                                }
                                Ok(OutgoingVideo::Delta(_)) if broken => stats.dropped += 1,
                                Ok(OutgoingVideo::Delta(datagrams)) if crate::tofu::DATAGRAM_SEND_BUFFER
                                    .saturating_sub(connection.datagram_send_buffer_space())
                                    + datagrams.iter().map(Bytes::len).sum::<usize>()
                                    > queue_limit(packetizer.bitrate_bps().unwrap_or_default()) =>
                                {
                                    // Better no picture than one that pushes out queued voice.
                                    stats.dropped += 1;
                                    broken = true;
                                    if let Some(encoder) = packetizer.encoder.as_mut() { encoder.request_refresh(); }
                                    packetizer.report_loss(timestamp);
                                }
                                Ok(OutgoingVideo::Delta(datagrams)) => {
                                    last_sent = Instant::now();
                                    let complete = datagrams.into_iter().all(|datagram| {
                                        let payload_len = datagram.len() - MEDIA_HEADER_SIZE;
                                        if let Err(e) = connection.send_datagram(datagram) {
                                            if connection.close_reason().is_none() {
                                                tracing::debug!("screen share datagram dropped: {e}");
                                                packetizer.request_keyframe();
                                                packetizer.report_loss(timestamp);
                                            }
                                            return false;
                                        }
                                        stats.sent_bytes += payload_len;
                                        true
                                    });
                                    if complete {
                                        stats.sent += 1;
                                    } else {
                                        stats.dropped += 1;
                                    }
                                }
                                Ok(OutgoingVideo::Dropped) => {
                                    stats.dropped += 1;
                                    packetizer.report_loss(timestamp);
                                }
                                // Not sent: the window does not count it, and `last_sent` stays put.
                                Ok(OutgoingVideo::Skipped) => { stats.skipped += 1; load.skipped += 1; }
                                Err(e) => break e.to_string(),
                            }
                        }
                        if connection.close_reason().is_some() {
                            break "connection closed".to_string();
                        }
                        let watched = viewers.watched.load(Ordering::SeqCst);
                        let confirmed = watched && viewers.requests.load(Ordering::SeqCst) > 0;
                        if last_probe.elapsed() >= if confirmed { PROBE_INTERVAL_WATCHED } else { PROBE_INTERVAL } {
                            last_probe = Instant::now();
                            let (audience, connection) = (viewers.clone(), connection.clone());
                            let requests = audience.requests.load(Ordering::SeqCst);
                            let mut header = MediaHeader::new_video_key(channel_id, sender_peer_id, 0, 0, 0, false);
                            header.set_screen_epoch(hooks.epoch);
                            runtime.spawn(async move {
                                if let Some(watched) = crate::session::probe_audience(&connection, &header).await {
                                    audience.answered(!watched, requests);
                                }
                            });
                        }

                        // Separate rate-control skips from sustained CPU overload.
                        let fallback_elapsed = fallback_since.elapsed();
                        if load.ready(fallback_elapsed) {
                            let average = load.cost(target_fps);
                            let dimensions = packetizer.dimensions();
                            let pace = load.pace(config.fps, target_fps, fallback_elapsed);
                            if target_fps > 30
                                && let Some(limit) = dimensions.and_then(|size| load.motion_limit(size))
                            {
                                packetizer.lower_resolution(limit, started.elapsed().as_millis() as u32);
                            } else if pace != target_fps {
                                // Change the admission clock now. The encoder follows without a
                                // restart, which would stall FFmpeg and the viewer.
                                target_fps = pace;
                                interval = Duration::from_secs_f64(1.0 / f64::from(target_fps));
                                packetizer.set_pace(target_fps);
                                capture_rate.store(target_fps, Ordering::Relaxed);
                                tracing::info!(target_fps, "Updated screen capture pacing");
                                if let Some(on_fallback) = &hooks.on_fps_fallback {
                                    on_fallback(target_fps);
                                }
                            }
                            // Resize only if even 30 FPS is out of reach.
                            if target_fps == 30
                                && let Some(dimensions) = dimensions
                                && let Some(limit) = load.resize(dimensions, fallback_elapsed)
                            {
                                // push_frame reinitializes the encoder and sends a new key frame.
                                packetizer.lower_resolution(limit, started.elapsed().as_millis() as u32);
                                tracing::info!(
                                    previous_width = dimensions.0,
                                    previous_height = dimensions.1,
                                    max_width = limit.0,
                                    max_height = limit.1,
                                    encode_ms = average.as_secs_f32() * 1000.0,
                                    "Lowering screen share resolution to sustain 30 FPS"
                                );
                            }
                            load = EncodeLoad::default();
                            fallback_since = Instant::now();
                        }

                        // Statistics every two seconds; a log line every ten.
                        let stats_elapsed = stats_since.elapsed();
                        if stats_elapsed >= Duration::from_secs(2) {
                            stats_since = Instant::now();
                            let captured_now = captured.swap(0, Ordering::Relaxed);
                            stats.dimensions = packetizer.dimensions().unwrap_or_default();
                            stats.target_bitrate_kbps = packetizer.bitrate_bps().unwrap_or_default() / 1000;
                            stats.watched = viewers.watched.load(Ordering::SeqCst);
                            stats.picture = if black_since.is_some_and(|at| at.elapsed() >= BLACK_FOR) {
                                PictureState::Black
                            } else { PictureState::Live };
                            let snapshot = stats.take(captured_now, stats_elapsed, target_fps);
                            if let Some(on_stats) = &hooks.on_stats {
                                on_stats(snapshot);
                            }
                            if log_since.elapsed() >= Duration::from_secs(10) {
                                log_since = Instant::now();
                                tracing::info!(
                                    "screen share: captured {:.0} fps, sent {:.0} fps, encode {:.1} ms, {} kbit/s",
                                    snapshot.captured_fps,
                                    snapshot.sent_fps,
                                    snapshot.encode_ms,
                                    snapshot.bitrate_kbps
                                );
                            }
                        }

                        let now = Instant::now();
                        next = next_encode_deadline(next, now, interval);
                        std::thread::sleep(next.saturating_duration_since(now));
                    };
                    // Tells the capture thread to stop too.
                    ended.end(reason);
                })
                .ok(),
        );
        threads.extend(capture);

        Self { stop, keyframe, loss, audience, slot, threads }
    }

    /// A viewer lost part of the stream and needs a key frame. Repeated requests also lower
    /// the bitrate.
    pub fn request_keyframe(&self) {
        self.audience.requested();
        self.keyframe.store(true, Ordering::Relaxed);
    }

    pub fn request_refresh(&self, loss: bool) {
        if loss { self.loss.store(true, Ordering::Relaxed); }
        self.request_keyframe();
    }

    /// True while the share is active; false once it has ended or been stopped.
    pub fn is_running(&self) -> bool {
        !self.stop.load(Ordering::Relaxed) && self.threads.iter().all(|t| !t.is_finished())
    }

    /// Stop sending at once, without waiting for the threads. [`stop`](Self::stop) still has to follow.
    pub fn halt(&self) {
        self.stop.store(true, Ordering::SeqCst);
        self.slot.1.notify_all();
    }

    /// Stop sharing. Nothing is sent once this returns. A source that is stuck in the system is
    /// left behind after a moment; its thread ends when the call returns.
    pub fn stop(&mut self) {
        self.halt();
        let mut threads = self.threads.drain(..);
        if let Some(encoder) = threads.next() { let _ = encoder.join(); }
        for capture in threads {
            let deadline = Instant::now() + CAPTURE_STOP_WAIT;
            while !capture.is_finished() && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(5));
            }
            if capture.is_finished() {
                let _ = capture.join();
            } else {
                tracing::warn!("The capture source does not respond; leaving it behind");
            }
        }
    }
}

impl Drop for ScreenSharer {
    fn drop(&mut self) {
        self.stop();
    }
}


// ---- screen sound ---------------------------------------------------------------------------

/// What a source of screen-sound packets reports when polled.
pub enum AudioPoll {
    Packet(MediaPacket),
    /// Nothing yet.
    Idle,
    /// The source ended.
    Closed,
}

/// Where encoded `ScreenAudio` packets come from: the loopback capturer, or a test channel.
pub trait AudioPacketSource {
    fn poll(&mut self, timeout: Duration) -> AudioPoll;
}

impl AudioPacketSource for std::sync::mpsc::Receiver<MediaPacket> {
    fn poll(&mut self, timeout: Duration) -> AudioPoll {
        match self.recv_timeout(timeout) {
            Ok(packet) => AudioPoll::Packet(packet),
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => AudioPoll::Idle,
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => AudioPoll::Closed,
        }
    }
}

impl AudioPacketSource for finch_screen::ScreenAudioCapturer {
    fn poll(&mut self, timeout: Duration) -> AudioPoll {
        match self.receiver().recv_timeout(timeout) {
            Ok(packet) => AudioPoll::Packet(packet),
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => AudioPoll::Idle,
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => AudioPoll::Closed,
        }
    }
}

/// Sends the sound of a shared screen to the viewers as datagrams, until stopped.
pub struct ScreenAudioForwarder {
    stop: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl ScreenAudioForwarder {
    /// Start forwarding. `make_source` runs on the new thread (the loopback capturer must live
    /// on the thread that created it); its error is returned here.
    pub fn start(
        connection: quinn::Connection,
        make_source: impl FnOnce() -> Result<Box<dyn AudioPacketSource>, String> + Send + 'static,
    ) -> Result<Self, String> {
        Self::start_with_epoch(connection, 0, make_source)
    }

    /// Forward screen audio with the same share epoch as its video.
    pub fn start_with_epoch(
        connection: quinn::Connection,
        epoch: u8,
        make_source: impl FnOnce() -> Result<Box<dyn AudioPacketSource>, String> + Send + 'static,
    ) -> Result<Self, String> {
        Self::start_with_end(connection, epoch, make_source, || {})
    }

    /// [`start_with_epoch`](Self::start_with_epoch); `on_lost` runs when the source ends by itself
    /// later on (the device is gone), but not after [`stop`](Self::stop).
    pub fn start_with_end(
        connection: quinn::Connection,
        epoch: u8,
        make_source: impl FnOnce() -> Result<Box<dyn AudioPacketSource>, String> + Send + 'static,
        on_lost: impl FnOnce() + Send + 'static,
    ) -> Result<Self, String> {
        let stop = Arc::new(AtomicBool::new(false));
        let stop_flag = stop.clone();
        let (ready_tx, ready_rx) = std::sync::mpsc::channel::<Result<(), String>>();
        let thread = std::thread::Builder::new()
            .name("screen-audio-send".into())
            .spawn(move || {
                let mut source = match make_source() {
                    Ok(source) => {
                        let _ = ready_tx.send(Ok(()));
                        source
                    }
                    Err(e) => {
                        let _ = ready_tx.send(Err(e));
                        return;
                    }
                };
                while !stop_flag.load(Ordering::Relaxed) {
                    match source.poll(Duration::from_millis(50)) {
                        AudioPoll::Packet(mut packet) => {
                            packet.header.set_screen_epoch(epoch);
                            // A dropped packet is a short glitch; the stream carries on.
                            let _ = connection.send_datagram(packet.encode());
                        }
                        AudioPoll::Idle => {}
                        AudioPoll::Closed => {
                            if !stop_flag.load(Ordering::SeqCst) { on_lost(); }
                            return;
                        }
                    }
                    if connection.close_reason().is_some() {
                        return;
                    }
                }
            })
            .map_err(|e| e.to_string())?;
        match ready_rx.recv_timeout(Duration::from_secs(5)) {
            Ok(Ok(())) => Ok(Self { stop, thread: Some(thread) }),
            Ok(Err(e)) => Err(e),
            Err(_) => {
                stop.store(true, Ordering::Relaxed);
                Err("screen sound capture did not start in time".into())
            }
        }
    }

    /// Send nothing more, without waiting for the thread.
    pub fn halt(&self) {
        self.stop.store(true, Ordering::SeqCst);
    }

    pub fn stop(&mut self) {
        self.halt();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

impl Drop for ScreenAudioForwarder {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use finch_screen::EncodedFrame;

    fn gradient(width: u32, height: u32) -> RawFrame {
        let mut data = Vec::with_capacity((width * height * 4) as usize);
        for y in 0..height {
            for x in 0..width {
                data.extend_from_slice(&[x as u8, y as u8, 0, 255]);
            }
        }
        RawFrame::new(width, height, PixelFormat::Bgra, Bytes::from(data))
    }

    fn filled(width: u32, height: u32, format: PixelFormat, px: [u8; 4]) -> RawFrame {
        let data: Vec<u8> = px.iter().copied().cycle().take((width * height * 4) as usize).collect();
        RawFrame::new(width, height, format, Bytes::from(data))
    }

    #[test]
    fn encoded_size_keeps_the_shape_within_the_limits() {
        assert_eq!(share_size(2560, 1440, 60), (1920, 1080));
        let (w, h) = share_size(3440, 1440, 60);
        assert_eq!(w, 1920);
        assert!(h % 2 == 0 && h <= 1080);
        assert!((f64::from(w) / f64::from(h) - 3440.0 / 1440.0).abs() < 0.01);
        assert_eq!(share_size(1920, 1080, 60), (1920, 1080));
        assert_eq!(share_size(1280, 960, 60), (1280, 960));
        assert_eq!(share_size(2560, 1440, 30), (2560, 1440));
        assert_eq!(share_size(1921, 1081, 30), (1920, 1080));
        assert!(encoded_size_within(10_000, 2, 1920, 1080).1 >= 2);
    }

    #[test]
    fn automatic_and_balanced_60_preserve_full_hd() {
        let auto = ShareConfig { fps: 60, bitrate_bps: None };
        assert_eq!(auto.size_limit(), (1920, 1080));
        assert_eq!(ShareConfig { fps: 60, bitrate_bps: Some(6_000_000) }.size_limit(), (1920, 1080));
        assert_eq!(ShareConfig { fps: 60, bitrate_bps: Some(4_000_000) }.size_limit(), (1280, 720));
        assert_eq!(ShareConfig { fps: 60, bitrate_bps: Some(8_000_000) }.size_limit(), (1920, 1080));
        assert_eq!(ShareConfig { fps: 60, bitrate_bps: Some(2_000_000) }.size_limit(), (1280, 720));
    }

    #[test]
    fn size_limit_depends_on_the_frame_rate() {
        assert_eq!(ShareConfig { fps: 60, bitrate_bps: Some(8_000_000) }.size_limit(), (MAX_WIDTH_60, MAX_HEIGHT_60));
        assert_eq!(ShareConfig { fps: 30, bitrate_bps: None }.size_limit(), (MAX_WIDTH, MAX_HEIGHT));
    }

    #[test]
    fn bitrate_follows_the_picture_and_the_frame_rate() {
        assert_eq!(default_bitrate(1920, 1080, 30), 5_184_000);
        assert_eq!(default_bitrate(1920, 1080, 60), 6_000_000);
        assert_eq!(default_bitrate(3840, 2160, 30), 8_000_000);
        assert_eq!(default_bitrate(640, 360, 60), 1_000_000);
    }

    #[test]
    fn bgra_frame_of_the_same_size_is_borrowed() {
        let frame = filled(8, 8, PixelFormat::Bgra, [1, 2, 3, 255]);
        let out = fit_to_bgra(&frame, 8, 8);
        assert!(matches!(out, Cow::Borrowed(_)));
        assert_eq!(&out[..4], &[1, 2, 3, 255]);
    }

    #[test]
    fn rgba_frame_of_the_same_size_is_swapped_to_bgra() {
        let frame = filled(8, 8, PixelFormat::Rgba, [200, 100, 50, 255]);
        let out = fit_to_bgra(&frame, 8, 8);
        assert!(matches!(out, Cow::Owned(_)));
        assert_eq!(&out[..4], &[50, 100, 200, 255]);
    }

    #[test]
    fn odd_size_is_cropped_to_the_even_size() {
        let frame = gradient(9, 5);
        let out = fit_to_bgra(&frame, 8, 4);
        assert_eq!(out.len(), 8 * 4 * 4);
        assert_eq!(&out[..4], &[0, 0, 0, 255]);
        assert_eq!(&out[(3 * 8 + 7) * 4..][..4], &[7, 3, 0, 255]);
    }

    #[test]
    fn downscaling_keeps_thin_lines_in_both_phases() {
        for offset in 0..2 {
            let mut frame = filled(8, 8, PixelFormat::Bgra, [0, 0, 0, 255]);
            let mut pixels = frame.data.to_vec();
            for pixel in pixels.as_chunks_mut::<4>().0.iter_mut().skip(offset).step_by(2) {
                pixel.copy_from_slice(&[200, 100, 40, 255]);
            }
            frame.data = pixels.into();
            let out = fit_to_bgra(&frame, 4, 4);
            assert_eq!(out.len(), 4 * 4 * 4);
            assert!(out.as_chunks::<4>().0.iter().all(|p| *p == [100, 50, 20, 255]));
        }
    }

    #[test]
    fn resend_only_when_asked_or_after_a_second() {
        assert!(!resend_last(false, Duration::from_millis(500)));
        assert!(resend_last(true, Duration::ZERO));
        assert!(resend_last(false, Duration::from_secs(1)));
    }

    #[test]
    fn skip_pressure_and_very_slow_encoding_lower_resolution_but_idle_does_not() {
        let span = Duration::from_secs(3);
        for (attempts, skipped, cost) in [(213, 200, 2000), (3, 0, 3300)] {
            let demand = EncodeLoad { fresh: attempts, attempts, skipped, total: Duration::from_millis(cost) };
            assert!(lower_resolution_on_overload((1920,1080), demand.cost(30), span).is_some());
        }
        let idle = EncodeLoad { attempts: 3, skipped: 2, total: span, ..Default::default() };
        assert_eq!(idle.cost(30), Duration::ZERO);
        let stalled = EncodeLoad { fresh: 12, attempts: 12, skipped: 10, total: Duration::from_millis(100) };
        assert_eq!(stalled.resize((1920,1080), Duration::from_millis(450)), Some((1280,720)));
        assert!(!idle.ready(Duration::from_millis(450)));
        assert_eq!(stalled.motion_limit((1280, 720)), Some((960, 540)));
        assert_eq!(stalled.motion_limit((640, 360)), None);
        assert_eq!(idle.motion_limit((1920, 1080)), None);
        let skips = EncodeLoad { attempts: 180, fresh: 180, skipped: 30, total: span };
        assert_eq!(skips.motion_limit((960, 540)), None);
    }

    #[test]
    fn static_capture_resumes_on_the_existing_encoder() {
        let done = Instant::now();
        let clock = CaptureClock(done);
        for delay in [1950, 2950] {
            assert!(!clock.needs_restart(done + Duration::from_millis(delay), true, false));
        }
    }

    #[test]
    fn a_slow_first_idr_does_not_make_an_active_capture_idle() {
        let start = Instant::now();
        let done = start + Duration::from_millis(650);
        let mut clock = CaptureClock(start);
        clock.finish(true, done);
        assert!(!clock.needs_restart(done + Duration::from_millis(16), true, true));
        assert!(clock.needs_restart(done + Duration::from_millis(150), false, true));
        // Re-sending a still image must not count as new capture activity.
        clock.finish(false, done + Duration::from_millis(900));
        assert!(clock.needs_restart(done + Duration::from_millis(1100), false, true));
    }

    #[test]
    fn demo_regression_overloaded_capture_responds_in_first_second() {
        let span = Duration::from_millis(650);
        let busy = EncodeLoad { fresh: 13, attempts: 13, skipped: 4, total: Duration::from_millis(610) };
        assert!(busy.ready(span));
        assert!(should_fall_back(60, busy.cost(60), span));
        assert_eq!(busy.resize((1920, 1080), span), Some((1280, 720)));
        let sparse = EncodeLoad { fresh: 2, attempts: 2, skipped: 0, total: Duration::from_millis(120) };
        assert!(!sparse.ready(span));
        let fast = EncodeLoad { fresh: 35, attempts: 35, skipped: 0, total: Duration::from_millis(400) };
        assert!(!fast.ready(span));
    }

    #[test]
    fn failed_key_write_is_not_reported_as_sent() {
        let mut window = StatsWindow::default();
        window.record_key_result(Err(()));
        let stats = window.take(1, Duration::from_secs(1), 30);
        assert_eq!(stats.sent_fps, 0.0);
        assert_eq!(stats.dropped_frames, 1);
    }

    #[test]
    fn a_late_encode_keeps_the_next_deadline_but_does_not_replay_a_long_stall() {
        let t = Instant::now();
        let step = Duration::from_micros(16667);
        let late = t + step + Duration::from_millis(2);
        let next = next_encode_deadline(t, late, step);
        assert_eq!(next_encode_deadline(next, late + Duration::from_millis(10), step), t + step * 2);
        let stall = t + Duration::from_millis(500);
        assert_eq!(next_encode_deadline(t, stall, step), stall);
    }

    #[test]
    fn viewer_stalls_first_reduce_rate_then_pixels_and_recover_without_waiting_minutes() {
        let mut p = ScreenPacketizer::new(ShareConfig { fps: 60, bitrate_bps: Some(8_000_000) }, 1, 2);
        for t in [1_000, 4_000, 7_000] { p.report_viewer_loss(t); }
        assert_eq!(p.bitrate_bps(), Some(8_000_000));
        p.report_viewer_loss(9_800);
        p.report_viewer_loss(9_820);
        p.report_viewer_loss(10_400);
        assert_eq!(p.bitrate_bps(), Some(8_000_000), "one loss at each of two viewers is no stall");
        p.report_viewer_loss(11_450);
        assert_eq!(p.bitrate_bps(), Some(6_000_000));
        assert_eq!(p.size_limit, (1920, 1080));
        p.report_viewer_loss(12_450);
        assert_eq!(p.bitrate_bps(), Some(6_000_000), "allow the old queue time to drain");
        p.report_viewer_loss(13_450);
        assert_eq!(p.bitrate_bps(), Some(3_000_000));
        assert_eq!(p.size_limit, (1280, 720));
        for at in [26_450, 32_450, 38_450, 44_450] { p.maybe_recover(at); }
        assert_eq!(p.bitrate_bps(), Some(8_000_000));
        assert_eq!(p.size_limit, (1920, 1080));
    }

    /// Encoder that records its configuration; a second one can be refused, as some drivers do.
    struct Fake {
        config: VideoEncoderConfig,
        built: Arc<Mutex<Vec<VideoEncoderConfig>>>,
        prepared: Option<Arc<Mutex<Vec<VideoEncoderConfig>>>>,
        key: bool,
    }

    impl FrameEncoder for Fake {
        fn encode_bgra(&mut self, _bgra: &[u8]) -> Result<EncodeOutcome, H264EncoderError> {
            Ok(EncodeOutcome::Frame(EncodedFrame {
                is_keyframe: std::mem::take(&mut self.key), data: Bytes::from_static(&[1; 64]), frame_id: 0,
            }))
        }
        fn prepare_upgrade(&self, config: VideoEncoderConfig) -> Option<std::sync::mpsc::Receiver<Box<dyn FrameEncoder>>> {
            let (tx, rx) = std::sync::mpsc::channel();
            if let Some(prepared) = &self.prepared {
                prepared.lock().unwrap().push(config);
                let next = Fake { config, built: self.built.clone(), prepared: self.prepared.clone(), key: true };
                tx.send(Box::new(next) as Box<dyn FrameEncoder>).unwrap();
            }
            Some(rx)
        }
        fn force_keyframe(&mut self) { self.key = true; }
        fn width(&self) -> u32 { self.config.width }
        fn height(&self) -> u32 { self.config.height }
    }

    type Configs = Arc<Mutex<Vec<VideoEncoderConfig>>>;

    /// A packetizer with [`Fake`] encoders, the ones it started and the ones it prepared aside.
    fn fake(config: ShareConfig, second_session: bool) -> (ScreenPacketizer, Configs, Configs) {
        let (built, prepared) = (Configs::default(), Configs::default());
        let (list, aside) = (built.clone(), prepared.clone());
        let p = ScreenPacketizer::with_encoder_factory(config, 1, 2, Box::new(move |config| {
            list.lock().unwrap().push(config);
            Ok(Box::new(Fake { config, built: list.clone(), prepared: second_session.then(|| aside.clone()), key: true }))
        }));
        (p, built, prepared)
    }

    fn blank(width: u32, height: u32) -> RawFrame {
        RawFrame::new(width, height, PixelFormat::Bgra, Bytes::from(vec![0; (width * height * 4) as usize]))
    }

    const AUTO_60: ShareConfig = ShareConfig { fps: 60, bitrate_bps: None };

    #[test]
    fn an_automatic_bitrate_follows_the_size_of_the_source() {
        let (mut p, _, prepared) = fake(AUTO_60, true);
        let (small, large) = (blank(640, 360), blank(1920, 1080));
        p.push_frame(&small, 0, 1200).unwrap();
        assert_eq!(p.bitrate_bps(), Some(1_000_000));
        for t in [100, 200, 300, 400, 500] { p.push_frame(&large, t, 1200).unwrap(); }
        assert_eq!((p.bitrate_bps(), p.dimensions()), (Some(6_000_000), Some((1920, 1080))));
        assert!(prepared.lock().unwrap().last().unwrap().bitrate_bps > 5_000_000);
        for t in [600, 700, 800, 900, 1000] { p.push_frame(&small, t, 1200).unwrap(); }
        assert_eq!((p.bitrate_bps(), p.dimensions()), (Some(1_000_000), Some((640, 360))));
        // A reduction in force stays in proportion.
        for t in [1_100, 1_200, 1_300, 1_400, 1_500] { p.push_frame(&large, t, 1200).unwrap(); }
        stall(&mut p, 3_000);
        assert_eq!(p.bitrate_bps(), Some(4_500_000));
        for t in [5_000, 5_100, 5_200, 5_300, 5_400] { p.push_frame(&small, t, 1200).unwrap(); }
        assert_eq!(p.bitrate_bps(), Some(750_000));
        // A chosen bitrate is a promise and does not follow anything.
        let (mut fixed, ..) = fake(ShareConfig { fps: 60, bitrate_bps: Some(8_000_000) }, true);
        fixed.push_frame(&small, 0, 1200).unwrap();
        for t in [100, 200, 300, 400] { fixed.push_frame(&large, t, 1200).unwrap(); }
        assert_eq!(fixed.bitrate_bps(), Some(8_000_000));
    }

    #[test]
    fn dragging_a_window_border_starts_few_encoders() {
        let (mut p, built, prepared) = fake(AUTO_60, true);
        for i in 0..600u32 {
            // Ten seconds; every picture has another size.
            let out = p.push_frame(&blank(640 + 2 * (i % 200), 400), i * 16, 1200).unwrap();
            assert!(!matches!(out, OutgoingVideo::Dropped | OutgoingVideo::Skipped));
        }
        assert_eq!(built.lock().unwrap().len(), 1);
        assert!(prepared.lock().unwrap().len() <= 6, "{}", prepared.lock().unwrap().len());
        for i in 600..640u32 { p.push_frame(&blank(800, 450), i * 16, 1200).unwrap(); }
        assert_eq!(p.dimensions(), Some((800, 450)), "the final size counts");
    }

    #[test]
    fn a_lower_pace_gives_each_picture_its_share_of_the_bitrate() {
        let (mut p, built, prepared) = fake(ShareConfig { fps: 60, bitrate_bps: Some(6_000_000) }, true);
        let frame = blank(1920, 1080);
        p.push_frame(&frame, 0, 1200).unwrap();
        for pace in [30, 60] {
            p.set_pace(pace);
            p.push_frame(&frame, 33, 1200).unwrap();
            assert_eq!(prepared.lock().unwrap().last().unwrap().fps, pace);
            assert_eq!(p.dimensions(), Some((1920, 1080)));
        }
        assert_eq!(built.lock().unwrap().len(), 1, "no restart");
    }

    #[test]
    fn a_refused_second_session_does_not_block_recovery_forever() {
        let (mut p, built, _) = fake(ShareConfig { fps: 60, bitrate_bps: Some(6_000_000) }, false);
        let frame = blank(1920, 1080);
        p.push_frame(&frame, 0, 1200).unwrap();
        stall(&mut p, 1_000);
        assert_eq!(p.bitrate_bps(), Some(4_500_000));
        let mut returned = None;
        for t in (3_000..120_000).step_by(100) {
            p.push_frame(&frame, t, 1200).unwrap();
            if p.bitrate_bps() == Some(6_000_000) { returned.get_or_insert(t); }
        }
        assert!(returned.is_some_and(|t| t < 80_000), "{returned:?} {:?}", built.lock().unwrap());
    }

    #[test]
    fn full_hd_returns_soon_after_a_passing_bottleneck() {
        let (mut p, ..) = fake(ShareConfig { fps: 60, bitrate_bps: Some(8_000_000) }, true);
        for at in [1_000, 4_000, 7_000] { stall(&mut p, at); }
        assert_eq!((p.bitrate_bps(), p.size_limit), (Some(1_000_000), (1280, 720)));
        let mut full_hd = None;
        for t in (8_200..200_000).step_by(100) {
            p.maybe_recover(t);
            if p.size_limit == (1920, 1080) { full_hd.get_or_insert(t - 8_200); }
        }
        assert!(full_hd.is_some_and(|ms| ms <= 40_000), "{full_hd:?}");
        assert_eq!(p.bitrate_bps(), Some(8_000_000));
    }

    #[test]
    fn the_wire_rate_fits_the_target_and_the_relay_limit() {
        for target in [500_000, 2_000_000, 4_000_000, 6_000_000, 8_000_000, 12_000_000u32] {
            let encoder = encoder_bitrate(target, 60, true);
            assert!(encoder < target && encoder >= target / 20 * 17, "{target}: {encoder}");
        }
        // The relay admits 1.5 MB of datagrams a second, voice and screen sound included.
        let mut p = ScreenPacketizer::with_encoder_factory(
            ShareConfig { fps: 60, bitrate_bps: Some(12_000_000) }, 1, 2,
            Box::new(|config| Ok(Box::new(Steady { config, first: true }))),
        );
        let frame = blank(16, 16);
        let sent: usize = (0..60).map(|i| match p.push_frame(&frame, i * 16, 1200).unwrap() {
            OutgoingVideo::Delta(datagrams) => datagrams.iter().map(Bytes::len).sum(),
            _ => 0,
        }).sum();
        assert!(sent < 1_500_000 && sent > 1_350_000, "{sent}");
    }

    /// Spends exactly its bitrate.
    struct Steady { config: VideoEncoderConfig, first: bool }
    impl FrameEncoder for Steady {
        fn encode_bgra(&mut self, _bgra: &[u8]) -> Result<EncodeOutcome, H264EncoderError> {
            let len = self.config.bitrate_bps as usize / 8 / usize::from(self.config.fps);
            Ok(EncodeOutcome::Frame(EncodedFrame {
                is_keyframe: std::mem::take(&mut self.first), data: Bytes::from(vec![1; len]), frame_id: 0,
            }))
        }
        fn force_keyframe(&mut self) {}
        fn width(&self) -> u32 { self.config.width }
        fn height(&self) -> u32 { self.config.height }
    }

    #[test]
    fn a_refused_key_frame_means_no_audience_unless_someone_has_asked_since() {
        let audience = Audience { watched: AtomicBool::new(true), requests: AtomicU32::new(0) };
        let watched = || audience.watched.load(Ordering::SeqCst);
        audience.answered(true, 0);
        assert!(!watched());
        audience.requested();
        assert!(watched());
        audience.answered(true, 0);
        assert!(watched(), "sent before the request");
        audience.answered(true, 1);
        assert!(!watched());
        audience.answered(false, 1);
        assert!(watched());
    }

    #[test]
    fn a_share_ends_once_however_its_thread_goes() {
        let ends = Arc::new(Mutex::new(Vec::new()));
        let guard = |stopped| {
            let ends = ends.clone();
            EndGuard {
                stop: Arc::new(AtomicBool::new(stopped)),
                on_end: Some(Box::new(move |reason| ends.lock().unwrap().push(reason))),
            }
        };
        let mut normal = guard(false);
        normal.end("closed".into());
        drop(normal);
        drop(guard(true));
        let panicking = guard(false);
        let _ = std::thread::spawn(move || { let _guard = panicking; panic!("test panic") }).join();
        assert_eq!(*ends.lock().unwrap(), ["closed", "internal error"]);
    }

    fn stall(p: &mut ScreenPacketizer, at: u32) {
        p.report_viewer_loss(at);
        p.report_viewer_loss(at + 600);
        p.report_viewer_loss(at + 1_200);
    }

    #[test]
    fn a_narrow_link_reaches_a_playable_rate_in_three_reductions() {
        let mut p = ScreenPacketizer::new(ShareConfig { fps: 60, bitrate_bps: Some(8_000_000) }, 1, 2);
        let mut rates = Vec::new();
        for at in [1_000, 4_000, 7_000, 10_000, 13_000] {
            stall(&mut p, at);
            rates.push(p.bitrate_bps().unwrap());
        }
        assert_eq!(rates, [6_000_000, 3_000_000, 1_000_000, 500_000, 500_000]);
        assert_eq!(p.size_limit, (960, 540));
    }

    #[test]
    fn a_first_viewer_that_cannot_start_does_not_wait_for_small_steps() {
        let mut p = ScreenPacketizer::new(ShareConfig { fps: 60, bitrate_bps: Some(8_000_000) }, 1, 2);
        p.audience_joined(60_000);
        let mut cuts = Vec::new();
        for i in 1..=8 {
            let before = p.bitrate_bps();
            p.report_viewer_loss(60_000 + i * 540);
            if p.bitrate_bps() != before { cuts.push((i * 540, p.bitrate_bps().unwrap())); }
        }
        assert_eq!(cuts, [(1_080, 3_000_000), (3_240, 1_000_000)]);
    }

    #[test]
    fn a_failed_return_to_full_hd_restores_720p_and_waits_longer_each_time() {
        let mut p = ScreenPacketizer::new(ShareConfig { fps: 60, bitrate_bps: Some(6_000_000) }, 1, 2);
        stall(&mut p, 1_000);
        assert_eq!((p.bitrate_bps(), p.size_limit), (Some(4_500_000), (1920, 1080)));
        stall(&mut p, 4_000);
        assert_eq!((p.bitrate_bps(), p.size_limit), (Some(3_000_000), (1280, 720)));
        let mut now = 4_600;
        let mut waits = Vec::new();
        for _ in 0..5 {
            // Climb until full HD is back, then fail.
            let calm_since = now;
            let mut first = true;
            while p.size_limit != (1920, 1080) {
                now += 1_000;
                let before = p.bitrate_bps();
                p.maybe_recover(now);
                if first && p.bitrate_bps() != before {
                    waits.push((now - calm_since) / 1_000);
                    first = false;
                }
            }
            let playable = p.recovery_trial.unwrap();
            now += 2_000;
            stall(&mut p, now);
            now += 600;
            assert_eq!(p.size_limit, (1280, 720));
            assert_eq!(p.bitrate_bps(), Some(playable.prior_bps));
        }
        assert_eq!(waits, [12, 48, 96, 192, 300]);
    }

    #[test]
    fn a_stall_right_after_undoing_a_raise_is_a_first_reduction() {
        let mut p = ScreenPacketizer::new(ShareConfig { fps: 60, bitrate_bps: Some(4_000_000) }, 1, 2);
        stall(&mut p, 1_000);
        stall(&mut p, 12_000);
        assert_eq!(p.bitrate_bps(), Some(1_500_000));
        p.maybe_recover(25_300);
        assert_eq!(p.bitrate_bps(), Some(1_875_000));
        stall(&mut p, 27_000);
        assert_eq!(p.bitrate_bps(), Some(1_500_000));
        stall(&mut p, 30_000);
        assert_eq!(p.bitrate_bps(), Some(750_000), "half, not a third");
    }

    #[test]
    fn isolated_losses_do_not_block_recovery() {
        let mut p = ScreenPacketizer::new(ShareConfig { fps: 60, bitrate_bps: Some(8_000_000) }, 1, 2);
        stall(&mut p, 1_000);
        assert_eq!(p.bitrate_bps(), Some(6_000_000));
        for at in [6_000, 13_000] { p.report_viewer_loss(at); }
        p.maybe_recover(16_000);
        assert_eq!(p.bitrate_bps(), Some(6_000_000), "a moment of calm is still required");
        p.maybe_recover(17_100);
        assert_eq!(p.bitrate_bps(), Some(7_500_000));
    }

    #[test]
    fn pending_or_failed_upgrade_keeps_the_live_encoder() {
        let mut p = ScreenPacketizer::new(ShareConfig { fps: 60, bitrate_bps: Some(2_000_000) }, 1, 2);
        stall(&mut p, 500);
        let frame = filled(16, 16, PixelFormat::Bgra, [10, 20, 30, 255]);
        p.push_frame(&frame, 2_000, 1200).unwrap();
        let (tx, rx) = std::sync::mpsc::channel::<Box<dyn FrameEncoder>>();
        p.upgrade = Some(rx);
        p.push_frame(&frame, 32_000, 1200).unwrap();
        assert_eq!(p.bitrate_bps(), Some(1_000_000));
        assert!(p.upgrade.is_some());
        drop(tx);
        p.push_frame(&frame, 32_016, 1200).unwrap();
        assert!(p.upgrade.is_none());
        assert!(p.encoder.is_some());
        assert_eq!(p.bitrate_bps(), Some(1_000_000));
        assert_eq!(p.recovery_step(64_000), None);
    }

    #[test]
    fn a_failed_quality_increase_keeps_the_last_playable_rate() {
        let mut p = ScreenPacketizer::new(ShareConfig { fps: 60, bitrate_bps: Some(2_000_000) }, 1, 2);
        stall(&mut p, 500);
        p.maybe_recover(32_000);
        assert_eq!(p.bitrate_bps(), Some(1_250_000));
        let (tx, rx) = std::sync::mpsc::channel::<Box<dyn FrameEncoder>>();
        tx.send(openh264_encoder(VideoEncoderConfig {
            width: 320, height: 180, fps: 60, bitrate_bps: 1_000_000,
        }).unwrap()).unwrap();
        p.rollback = Some(rx);
        p.report_viewer_loss(33_000);
        p.report_viewer_loss(33_600);
        assert_eq!(p.dimensions(), Some((320, 180)));
        assert!(p.rollback.is_none());
        p.maybe_recover(65_000);
        assert_eq!(p.bitrate_bps(), Some(1_000_000));
        assert_eq!(p.size_limit, (1280, 720));
        p.maybe_recover(154_000);
        assert_eq!(p.bitrate_bps(), Some(1_250_000));
    }

    #[test]
    fn motion_survives_moderate_pressure_and_resumes_after_overload() {
        let window = Duration::from_secs(3);
        let samples = |n, ms| EncodeLoad {
            attempts: n, fresh: n, skipped: 0,
            total: Duration::from_millis(u64::from(n * ms)),
        };
        assert_eq!(samples(150, 20).pace(60, 60, window), 60);
        assert_eq!(samples(90, 32).pace(60, 60, window), 30);
        assert_eq!(samples(90, 21).pace(60, 30, window), 30);
        assert_eq!(samples(1, 5).pace(60, 30, window), 30);
        assert_eq!(samples(90, 12).pace(60, 30, window), 60);
        assert_eq!(samples(90, 9).pace(30, 30, window), 30);
    }

    #[test]
    fn one_sixtieth_of_a_second_is_still_within_the_60fps_budget() {
        assert!(!should_fall_back(60, Duration::from_micros(16_500), Duration::from_secs(3)));
    }

    #[test]
    fn falls_back_only_for_a_slow_60_fps_share_over_three_seconds() {
        let slow = Duration::from_millis(17);
        let window = Duration::from_secs(3);
        assert!(should_fall_back(60, slow, window));
        assert!(!should_fall_back(30, slow, window), "already at 30");
        assert!(!should_fall_back(60, Duration::from_millis(15), window), "not slower than 15 ms");
        assert!(!should_fall_back(60, slow, Duration::from_secs(2)), "window too short");
    }

    #[test]
    fn slow_30_fps_encoding_gets_a_smaller_picture() {
        let window = Duration::from_secs(3);
        assert_eq!(lower_resolution_on_overload((3840, 2160), Duration::from_millis(100), window), Some((1920, 1080)));
        assert_eq!(lower_resolution_on_overload((1920, 1080), Duration::from_millis(40), window), Some((1280, 720)));
        assert_eq!(lower_resolution_on_overload((1280, 720), Duration::from_millis(16), window), None);
        assert_eq!(lower_resolution_on_overload((640, 360), Duration::from_millis(40), window), None);
        assert_eq!(lower_resolution_on_overload((1920, 1080), Duration::from_millis(40), Duration::from_secs(1)), None);
    }

    #[test]
    fn stats_include_encoded_pictures_lost_before_send() {
        let mut window = StatsWindow::default();
        window.record_encoded(Duration::from_millis(5));
        window.record_encoded(Duration::from_millis(5));
        window.sent = 1;
        window.dropped = 1;
        let stats = window.take(3, Duration::from_secs(2), 30);
        assert_eq!(stats.encoded_fps, 1.0);
        assert_eq!(stats.sent_fps, 0.5);
        assert_eq!(stats.dropped_frames, 1);
    }

    #[test]
    fn stats_count_sent_frames_per_second() {
        let mut window = StatsWindow::default();
        for _ in 0..60 {
            window.sent_bytes += 1_000;
            window.record_encoded(Duration::from_millis(5));
            window.sent += 1;
        }
        let stats = window.take(60, Duration::from_secs(2), 30);
        assert_eq!(stats.sent_fps, 30.0);
        assert_eq!(stats.captured_fps, 30.0);
        assert!((stats.encode_ms - 5.0).abs() < 0.01);
        assert_eq!(stats.bitrate_kbps, 240);
        assert_eq!(window.take(0, Duration::from_secs(2), 30).bitrate_kbps, 0);
        assert_eq!(stats.target_fps, 30);
    }

    #[test]
    fn stats_without_frames_are_zero_and_the_window_restarts() {
        let mut window = StatsWindow::default();
        let stats = window.take(0, Duration::ZERO, 60);
        assert_eq!(stats.encode_ms, 0.0);
        assert_eq!(stats.sent_fps, 0.0);
        assert_eq!(stats.captured_fps, 0.0);
        assert_eq!(stats.bitrate_kbps, 0);
        assert_eq!(window.take(0, Duration::from_secs(1), 60).sent_fps, 0.0);
    }

    #[test]
    fn demo_regression_cpu_fallback_does_not_cut_bitrate_twice() {
        let mut p = ScreenPacketizer::new(ShareConfig { fps: 60, bitrate_bps: None }, 1, 2);
        let frame = RawFrame::new(1920, 1080, PixelFormat::Bgra, Bytes::from(vec![0u8; 1920 * 1080 * 4]));
        p.push_frame(&frame, 0, 1200).unwrap();
        p.set_fps(30);
        p.lower_resolution((960, 540), 400);
        p.push_frame(&frame, 434, 1200).unwrap();
        assert_eq!(p.bitrate_bps(), Some(default_bitrate(1920, 1080, 30)));
    }

    #[test]
    fn a_share_that_falls_back_to_30_keeps_its_size_and_uses_the_30_fps_bitrate() {
        let mut p = ScreenPacketizer::new(ShareConfig { fps: 60, bitrate_bps: None }, 1, 2);
        let frame = RawFrame::new(2560, 1440, PixelFormat::Bgra, Bytes::from(vec![0u8; 2560 * 1440 * 4]));
        p.push_frame(&frame, 0, 1200).unwrap();
        assert_eq!(p.dimensions(), Some((1920, 1080)));
        assert_eq!(p.bitrate_bps(), Some(6_000_000));

        p.set_fps(30);
        let out = p.push_frame(&frame, 33, 1200).unwrap();
        assert!(matches!(out, OutgoingVideo::KeyFrame { .. }));
        assert_eq!(p.dimensions(), Some((1920, 1080)));
        assert_eq!(p.bitrate_bps(), Some(5_184_000));
    }

    /// Test encoder: the second picture is skipped, the others are coded (the first as a key frame).
    struct SkipSecond {
        calls: u32,
        next_id: u16,
        key_requests: Arc<AtomicU32>,
    }

    impl FrameEncoder for SkipSecond {
        fn encode_bgra(&mut self, _bgra: &[u8]) -> Result<EncodeOutcome, H264EncoderError> {
            self.calls += 1;
            if self.calls == 2 {
                return Ok(EncodeOutcome::Skipped);
            }
            let frame_id = self.next_id;
            self.next_id = self.next_id.wrapping_add(1);
            Ok(EncodeOutcome::Frame(EncodedFrame {
                is_keyframe: self.calls == 1,
                data: Bytes::from_static(&[0, 0, 0, 1, 0x41, 1, 2, 3]),
                frame_id,
            }))
        }

        fn force_keyframe(&mut self) {
            self.key_requests.fetch_add(1, Ordering::SeqCst);
        }

        fn width(&self) -> u32 {
            16
        }

        fn height(&self) -> u32 {
            16
        }
    }

    #[test]
    fn a_skipped_frame_is_dropped_without_a_key_frame() {
        let key_requests = Arc::new(AtomicU32::new(0));
        let shared = Arc::clone(&key_requests);
        let mut p = ScreenPacketizer::with_encoder_factory(
            ShareConfig { fps: 30, bitrate_bps: Some(4_000_000) },
            1,
            2,
            Box::new(move |_config| {
                Ok(Box::new(SkipSecond { calls: 0, next_id: 0, key_requests: Arc::clone(&shared) }) as Box<dyn FrameEncoder>)
            }),
        );
        let frame = filled(16, 16, PixelFormat::Bgra, [10, 20, 30, 255]);

        let first = p.push_frame(&frame, 0, 1200).unwrap();
        assert!(matches!(first, OutgoingVideo::KeyFrame { .. }), "got {first:?}");
        let skipped = p.push_frame(&frame, 33, 1200).unwrap();
        assert!(matches!(skipped, OutgoingVideo::Skipped), "got {skipped:?}");
        let third = p.push_frame(&frame, 66, 1200).unwrap();
        assert!(matches!(third, OutgoingVideo::Delta(_)), "got {third:?}");
        assert_eq!(key_requests.load(Ordering::SeqCst), 1, "only the first frame asks for a key frame");
    }
}
