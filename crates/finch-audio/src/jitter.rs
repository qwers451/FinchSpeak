//! Adaptive Jitter Buffer with 16-bit sequence number extension and Opus PLC.
//!
//! Converts wrapping 16-bit sequence numbers into monotonic 64-bit indexes,
//! adapts buffer delay (40 ms – 200 ms) to the 95th percentile of recent arrival jitter,
//! and invokes Opus Packet Loss Concealment (PLC) when packets are delayed or lost.

use std::collections::BTreeMap;
use std::time::Instant;

use bytes::Bytes;
use finch_protocol::media::MediaHeader;

use crate::opus::OpusVoiceDecoder;
use crate::resampler::FRAME_SIZE_48K;

/// Minimum jitter buffer delay (2 packets = 40 ms).
pub const MIN_BUFFER_PACKETS: usize = 2;

/// Maximum jitter buffer delay and queue bound (10 packets = 200 ms).
pub const MAX_BUFFER_PACKETS: usize = 10;

/// Smallest queue bound (6 packets = 120 ms), used while the network is calm.
const MIN_QUEUE_PACKETS: usize = 6;

/// Arrival-jitter samples behind the target depth: 100 packets = 2 s of 20 ms frames.
const JITTER_WINDOW: usize = 100;

/// Sorted index of the 95th percentile in the window (nearest rank: ceil(0.95 * 100) - 1).
const P95_INDEX: usize = JITTER_WINDOW * 95 / 100 - 1;

/// Frames to wait for a second packet before playout starts (6 packets = 120 ms).
const MAX_PRIMING_FRAMES: usize = 6;

/// How far behind the newest packet playout may fall before it resynchronizes (18 packets).
const RESYNC_LAG_PACKETS: u64 = 18;

/// Do not keep asking Opus to invent speech after the sender has stopped.
const MAX_CONCEALMENT_FRAMES: usize = 6;

/// Result of popping an audio frame from the jitter buffer.
#[derive(Debug, PartialEq, Eq)]
pub enum PlayoutResult {
    /// Normal packet successfully decoded.
    Normal,
    /// Packet was missing; synthesized smoothly via Opus PLC.
    Concealed,
    /// Buffer is still gathering initial packets before starting playout.
    Buffering,
    /// Stream is currently silent or empty.
    Empty,
}

/// A stored packet in the jitter buffer queue.
struct QueuedPacket {
    _timestamp: u32,
    payload: Bytes,
    flags: u8,
}

/// Adaptive Jitter Buffer for one speaker.
pub struct JitterBuffer {
    last_seq: Option<u16>,
    last_extended_seq: u64,
    next_playout_seq: Option<u64>,
    /// Preserve the late-packet boundary when an idle stream releases its playout pointer.
    retired_before: Option<u64>,
    queue: BTreeMap<u64, QueuedPacket>,
    decoder: OpusVoiceDecoder,

    // RFC 3550 Jitter estimation (smoothed, for diagnostics) and the arrival-jitter window
    // that sets the target depth. Ring buffer of in-order samples, preallocated.
    last_transit: Option<(Instant, u32)>,
    /// Units of the packet time stamps in a millisecond.
    ticks_per_ms: f64,
    jitter_ms: f64,
    jitter_window: [f64; JITTER_WINDOW],
    jitter_window_next: usize,
    target_packets: usize,

    // Packet loss tracking
    total_expected: u64,
    total_lost: u64,

    /// True until `target_packets` are queued (start of a talk spurt or after an underrun).
    priming: bool,
    /// While re-buffering after an underrun, fill with PLC instead of silence.
    conceal_while_priming: bool,
    priming_frames: usize,
    concealed_frames: usize,
}

impl JitterBuffer {
    /// Create a new mono jitter buffer for a remote participant's voice.
    pub fn new() -> Result<Self, crate::opus::AudioOpusError> {
        Ok(Self::with_decoder(OpusVoiceDecoder::new()?))
    }

    /// Create a jitter buffer for screen-share sound: same queue and playout, stereo output.
    pub fn new_stereo() -> Result<Self, crate::opus::AudioOpusError> {
        // Screen sound counts samples at 48 kHz, voice counts milliseconds.
        Ok(Self { ticks_per_ms: 48.0, ..Self::with_decoder(OpusVoiceDecoder::new_stereo()?) })
    }

    fn with_decoder(decoder: OpusVoiceDecoder) -> Self {
        Self {
            last_seq: None,
            last_extended_seq: 0,
            next_playout_seq: None,
            retired_before: None,
            queue: BTreeMap::new(),
            decoder,
            last_transit: None,
            ticks_per_ms: 1.0,
            jitter_ms: 0.0,
            jitter_window: [0.0; JITTER_WINDOW],
            jitter_window_next: 0,
            target_packets: MIN_BUFFER_PACKETS,
            total_expected: 0,
            total_lost: 0,
            priming: true,
            conceal_while_priming: false,
            priming_frames: 0,
            concealed_frames: 0,
        }
    }

    /// Push an arriving media packet into the jitter buffer.
    pub fn push(&mut self, header: &MediaHeader, payload: Bytes, now: Instant) {
        // Expand 16-bit sequence to 64-bit monotonic sequence
        let extended_seq = match self.last_seq {
            None => {
                self.last_seq = Some(header.sequence);
                self.last_extended_seq = header.sequence as u64;
                header.sequence as u64
            }
            Some(last_seq) => {
                // Signed 16-bit difference handles sequence rollover seamlessly
                let delta = header.sequence.wrapping_sub(last_seq) as i16;
                // An old packet from before the first observed cycle has no
                // representable index. Never turn -1 into a far-future u64::MAX.
                let Some(ext) = self.last_extended_seq.checked_add_signed(i64::from(delta)) else {
                    return;
                };

                // Update last seen if this is the newest packet
                if delta > 0 {
                    self.last_seq = Some(header.sequence);
                    self.last_extended_seq = ext;
                }
                ext
            }
        };

        // A duplicate of a queued packet carries no new timing information.
        if self.queue.contains_key(&extended_seq) {
            return;
        }

        // RFC 3550 inter-arrival jitter over every non-duplicate arrival, late ones included:
        // a packet that missed its playout slot is exactly the lateness the target must absorb.
        if let Some((last_arrival, last_timestamp)) = self.last_transit {
            let arrival_diff_ms = now.duration_since(last_arrival).as_secs_f64() * 1000.0;
            // Reordered packets have a negative timestamp delta. Keep wrapping at
            // u32 rollover without interpreting a backwards step as years of jitter.
            let timestamp_diff_ms = header.timestamp.wrapping_sub(last_timestamp) as i32 as f64
                / self.ticks_per_ms;

            let d = (arrival_diff_ms - timestamp_diff_ms).abs();
            self.jitter_ms += (d - self.jitter_ms) / 16.0;

            self.record_jitter_sample(d);
            // Adapt target buffer depth to the 95th percentile of recent arrival jitter.
            self.target_packets = self.target_from_window();
        }
        self.last_transit = Some((now, header.timestamp));

        // Ignore old arrivals for playout: their slot has already been played or concealed.
        if self.next_playout_seq.or(self.retired_before).is_some_and(|next| extended_seq < next) {
            return;
        }

        // Insert into queue
        self.queue.insert(
            extended_seq,
            QueuedPacket {
                _timestamp: header.timestamp,
                payload,
                flags: header.flags,
            },
        );

        // Bound latency: if the sender runs ahead of playout, drop the oldest packets.
        let mut removed = 0u64;
        let bound = self.queue_bound();
        while self.queue.len() > bound {
            self.queue.pop_first();
            removed += 1;
        }
        // Missing packets still own a playout slot (PLC). Advance over them only
        // when intentionally discarding a real backlog, not on every new arrival.
        if removed > 0
            && let (Some(next), Some(&oldest)) = (self.next_playout_seq, self.queue.keys().next())
            && next < oldest
        {
            let covered = oldest - next;
            self.total_expected += covered;
            // Intentionally skipped real packets are accounted as played;
            // absent slots passed during catch-up remain genuine losses.
            self.total_lost += covered.saturating_sub(removed);
            self.next_playout_seq = Some(oldest);
        }

        // Initialize playout pointer if starting fresh
        if self.next_playout_seq.is_none()
            && let Some(&first_seq) = self.queue.keys().next()
        {
            self.next_playout_seq = Some(first_seq);
        }
    }

    /// Append one arrival-jitter sample (ms) to the ring buffer.
    fn record_jitter_sample(&mut self, jitter_ms: f64) {
        self.jitter_window[self.jitter_window_next] = jitter_ms;
        self.jitter_window_next = (self.jitter_window_next + 1) % JITTER_WINDOW;
    }

    /// Queue bound: the target plus three packets of headroom, never below the 120 ms floor
    /// and never above the 200 ms ceiling. A calm network therefore keeps the old short queue.
    fn queue_bound(&self) -> usize {
        (self.target_packets + 3).clamp(MIN_QUEUE_PACKETS, MAX_BUFFER_PACKETS)
    }

    /// Target depth in packets: `ceil(p95 / 20 ms) + 1`, clamped to the buffer limits.
    /// The percentile is over all 100 slots; slots not yet filled read as zero jitter, so a
    /// single early sample cannot set the depth for the whole window. The percentile is taken
    /// on a stack copy of the window, so this never allocates.
    fn target_from_window(&self) -> usize {
        let mut scratch = self.jitter_window;
        let (_, p95_ms, _) = scratch.select_nth_unstable_by(P95_INDEX, f64::total_cmp);
        let needed_packets = (*p95_ms / 20.0).ceil() as usize + 1;
        needed_packets.clamp(MIN_BUFFER_PACKETS, MAX_BUFFER_PACKETS)
    }

    fn finish_spurt(&mut self) {
        self.retired_before = self.next_playout_seq;
        self.next_playout_seq = None;
        self.last_transit = None;
        self.priming = true;
        self.conceal_while_priming = false;
        self.priming_frames = 0;
        self.concealed_frames = 0;
    }

    fn conceal(&mut self, output: &mut [f32]) -> PlayoutResult {
        if self.queue.is_empty() && self.concealed_frames >= MAX_CONCEALMENT_FRAMES {
            self.finish_spurt();
            output.fill(0.0);
            return PlayoutResult::Empty;
        }
        self.concealed_frames += 1;
        if self.decoder.decode_plc(output).is_err() {
            output.fill(0.0);
        }
        PlayoutResult::Concealed
    }

    /// Read and decode the next 20 ms frame: 960 samples per channel @ 48 kHz (`output` is
    /// 960 long for voice, 1920 interleaved for screen-share sound).
    /// If the required packet has not arrived, synthesizes speech via Opus PLC.
    pub fn pop_frame(&mut self, output: &mut [f32]) -> PlayoutResult {
        debug_assert_eq!(output.len(), FRAME_SIZE_48K * self.decoder.channels());
        let playout_seq = match self.next_playout_seq {
            Some(seq) => seq,
            None => {
                output.fill(0.0);
                return PlayoutResult::Empty;
            }
        };

        // Buffer `target_packets` at the start of every talk spurt and after an underrun
        if self.priming {
            let complete = self.queue.values().any(|packet|
                packet.flags & finch_protocol::media::FLAG_SILENCE != 0);
            if self.queue.len() < self.target_packets && !complete
                && (self.queue.is_empty() || self.priming_frames < MAX_PRIMING_FRAMES)
            {
                self.priming_frames += 1;
                if self.conceal_while_priming {
                    return self.conceal(output);
                }
                output.fill(0.0);
                return PlayoutResult::Buffering;
            }
            self.priming = false;
            self.conceal_while_priming = false;
            self.priming_frames = 0;
        }

        // A valid capture pre-roll is five packets. Do not trim it to the smaller
        // adaptive target: those oldest packets contain the beginning of the word.
        // push() still enforces the hard ten-packet / 200 ms queue bound.

        // Underrun: nothing queued at all means playout is ahead of the network, not that the
        // packet was lost. Hold position and re-buffer to the current target instead.
        if self.queue.is_empty() {
            self.priming = true;
            self.conceal_while_priming = true;
            return self.conceal(output);
        }

        self.total_expected += 1;

        if let Some(packet) = self.queue.remove(&playout_seq) {
            // Check if this was silence end packet
            let is_silence = (packet.flags & finch_protocol::media::FLAG_SILENCE) != 0;

            if self.decoder.decode(&packet.payload, output).is_ok() {
                self.concealed_frames = 0;
                self.next_playout_seq = Some(playout_seq + 1);

                if is_silence && self.queue.is_empty() {
                    // Reset playout on silence end; the next spurt is buffered again
                    self.finish_spurt();
                }
                PlayoutResult::Normal
            } else {
                self.next_playout_seq = Some(playout_seq + 1);
                self.conceal(output)
            }
        } else {
            // Packet loss. If the next packet is already queued, its in-band FEC rebuilds this
            // slot. It stays queued and is decoded normally at its own playout slot.
            self.total_lost += 1;
            self.next_playout_seq = Some(playout_seq + 1);

            let rebuilt = match self.queue.get(&(playout_seq + 1)) {
                Some(next) => self.decoder.decode_fec(&next.payload, output).is_ok(),
                None => false,
            };

            // If we have fallen too far behind incoming packets, resynchronize
            if let Some(&newest_seq) = self.queue.keys().next_back()
                && newest_seq.saturating_sub(playout_seq) > RESYNC_LAG_PACKETS
                && let Some(&oldest_queued) = self.queue.keys().next()
            {
                self.next_playout_seq = Some(oldest_queued);
            }

            if rebuilt {
                self.concealed_frames += 1;
                PlayoutResult::Concealed
            } else {
                // No usable successor: fall back to Opus PLC to smooth over the gap
                self.conceal(output)
            }
        }
    }

    /// Number of packets currently waiting in the playout queue.
    pub fn buffered_len(&self) -> usize {
        self.queue.len()
    }

    /// Cumulative `(packets expected, packets lost)`, for loss over a recent window.
    pub fn counters(&self) -> (u64, u64) {
        (self.total_expected, self.total_lost)
    }

    /// Current loss percentage (0.0 to 1.0).
    pub fn loss_rate(&self) -> f64 {
        if self.total_expected == 0 {
            0.0
        } else {
            self.total_lost as f64 / self.total_expected as f64
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::opus::OpusVoiceEncoder;

    #[test]
    fn lost_end_marker_eventually_produces_exact_silence() {
        let mut buffer = JitterBuffer::new().unwrap();
        let payload = opus_frame();
        let mut output = [0.0; FRAME_SIZE_48K];
        push_seq(&mut buffer, 0, false, &payload);
        push_seq(&mut buffer, 1, false, &payload);
        assert_eq!(buffer.pop_frame(&mut output), PlayoutResult::Normal);
        assert_eq!(buffer.pop_frame(&mut output), PlayoutResult::Normal);
        for _ in 0..50 {
            buffer.pop_frame(&mut output);
        }
        assert_eq!(buffer.pop_frame(&mut output), PlayoutResult::Empty,
            "an absent end marker must not synthesize PLC indefinitely");
        assert!(output.iter().all(|sample| *sample == 0.0));
    }

    #[test]
    fn delayed_end_marker_does_not_wait_for_another_packet() {
        let mut buffer = JitterBuffer::new().unwrap();
        let payload = opus_frame();
        let mut output = [0.0; FRAME_SIZE_48K];
        push_seq(&mut buffer, 0, false, &payload);
        push_seq(&mut buffer, 1, false, &payload);
        buffer.pop_frame(&mut output);
        buffer.pop_frame(&mut output);
        buffer.pop_frame(&mut output); // temporarily empty, starts rebuffering
        push_seq(&mut buffer, 2, true, &payload);
        assert_eq!(buffer.pop_frame(&mut output), PlayoutResult::Normal,
            "the end marker already completes the talk spurt");
        assert_eq!(buffer.pop_frame(&mut output), PlayoutResult::Empty);
    }

    #[test]
    fn initial_preroll_is_not_discarded_as_network_backlog() {
        let mut buffer = JitterBuffer::new().unwrap();
        let payload = opus_frame();
        let mut output = [0.0; FRAME_SIZE_48K];
        // VoiceCapture sends four preceding frames plus the activating frame at once.
        for seq in 0..5 {
            push_seq(&mut buffer, seq, false, &payload);
        }
        assert_eq!(buffer.pop_frame(&mut output), PlayoutResult::Normal);
        assert_eq!(buffer.next_playout_seq, Some(1),
            "the first samples of a word must reach the decoder");
        for seq in 1..5 {
            assert_eq!(buffer.pop_frame(&mut output), PlayoutResult::Normal);
            assert_eq!(buffer.next_playout_seq, Some(seq + 1));
        }
    }

    #[test]
    fn a_new_arrival_does_not_skip_a_missing_playout_slot() {
        let mut buffer = JitterBuffer::new().unwrap();
        let payload = opus_frame();
        let mut output = [0.0; FRAME_SIZE_48K];
        push_seq(&mut buffer, 0, false, &payload);
        push_seq(&mut buffer, 2, false, &payload);
        assert_eq!(buffer.pop_frame(&mut output), PlayoutResult::Normal); // slot 0
        push_seq(&mut buffer, 3, false, &payload);
        assert_eq!(buffer.pop_frame(&mut output), PlayoutResult::Concealed); // slot 1
        assert_eq!(buffer.pop_frame(&mut output), PlayoutResult::Normal); // slot 2
    }

    /// Packets of screen sound every 20 ms, a pause in the middle.
    fn screen_sound_target(mut buffer: JitterBuffer, step: u32) -> usize {
        let payload = opus_frame();
        let (start, mut deepest) = (Instant::now(), 0);
        for n in 0..100u32 {
            let pause = if n >= 60 { 3_000 } else { 0 };
            // The clock of a long share wraps around.
            let clock = (u32::MAX - 10_000).wrapping_add(n * step);
            let header = MediaHeader::new_audio(1, 2, n as u16, clock, false, false);
            buffer.push(&header, payload.clone(), start + std::time::Duration::from_millis(u64::from(n * 20 + pause)));
            deepest = deepest.max(buffer.target_packets);
        }
        deepest
    }

    #[test]
    fn steady_screen_sound_keeps_the_smallest_buffer() {
        assert_eq!(screen_sound_target(JitterBuffer::new_stereo().unwrap(), 960), MIN_BUFFER_PACKETS);
        assert_eq!(screen_sound_target(JitterBuffer::new().unwrap(), 20), MIN_BUFFER_PACKETS, "voice counts milliseconds");
    }

    #[test]
    fn reordered_timestamps_do_not_look_like_a_multi_year_delay() {
        let mut buffer = JitterBuffer::new().unwrap();
        let payload = opus_frame();
        let start = Instant::now();
        for (index, (seq, timestamp)) in [(0, 100), (2, 140), (1, 120), (3, 160)].into_iter().enumerate() {
            buffer.push(&MediaHeader::new_audio(1, 1, seq, timestamp, false, false), payload.clone(), start + std::time::Duration::from_millis(index as u64 * 20));
        }
        assert!(buffer.jitter_ms < 20.0, "reordering produced {} ms jitter", buffer.jitter_ms);
        assert_eq!(buffer.target_packets, MIN_BUFFER_PACKETS);
    }

    #[test]
    fn timestamp_rollover_preserves_twenty_millisecond_spacing() {
        let mut buffer = JitterBuffer::new().unwrap();
        let payload = opus_frame();
        let start = Instant::now();
        for (index, timestamp) in [u32::MAX - 19, 0, 20].into_iter().enumerate() {
            buffer.push(&MediaHeader::new_audio(1, 1, index as u16, timestamp, false, false), payload.clone(), start + std::time::Duration::from_millis(index as u64 * 20));
        }
        assert!(buffer.jitter_ms < 0.01);
    }

    #[test]
    fn test_jitter_buffer_sequence_rollover() {
        let mut buffer = JitterBuffer::new().unwrap();
        let now = Instant::now();

        let mut encoder = OpusVoiceEncoder::new(64).unwrap();
        let dummy = [0.1f32; FRAME_SIZE_48K];
        let opus_data = encoder.encode(&dummy).unwrap();

        // Sequence just before u16 overflow (65534, 65535, 0, 1)
        let seqs = [65534u16, 65535u16, 0u16, 1u16];

        for &s in &seqs {
            let header = MediaHeader::new_audio(1, 1, s, (s as u32) * 20, false, false);
            buffer.push(&header, opus_data.clone(), now);
        }

        assert_eq!(buffer.queue.len(), 4);
        let keys: Vec<u64> = buffer.queue.keys().copied().collect();
        assert_eq!(keys, vec![65534, 65535, 65536, 65537]);
    }

    #[test]
    fn test_jitter_buffer_playout_and_plc() {
        let mut buffer = JitterBuffer::new().unwrap();
        let now = Instant::now();

        let mut encoder = OpusVoiceEncoder::new(64).unwrap();
        let dummy = [0.2f32; FRAME_SIZE_48K];
        let opus_data = encoder.encode(&dummy).unwrap();

        // Push packet 0 and packet 2 (packet 1 dropped in network)
        let h0 = MediaHeader::new_audio(1, 1, 0, 0, false, false);
        buffer.push(&h0, opus_data.clone(), now);

        let h2 = MediaHeader::new_audio(1, 1, 2, 40, false, false);
        buffer.push(&h2, opus_data.clone(), now);

        let mut out = [0.0f32; FRAME_SIZE_48K];

        // Playout packet 0
        let r0 = buffer.pop_frame(&mut out);
        assert_eq!(r0, PlayoutResult::Normal);

        // Playout packet 1 (missing => PLC concealment)
        let r1 = buffer.pop_frame(&mut out);
        assert_eq!(r1, PlayoutResult::Concealed);

        // Playout packet 2 (arrived)
        let r2 = buffer.pop_frame(&mut out);
        assert_eq!(r2, PlayoutResult::Normal);
    }

    /// Speech-like test signal: a few voice-band partials under a slow syllable envelope.
    fn speech_like(frame_index: usize) -> [f32; FRAME_SIZE_48K] {
        let tau = 2.0 * std::f32::consts::PI;
        std::array::from_fn(|i| {
            let t = (frame_index * FRAME_SIZE_48K + i) as f32 / 48_000.0;
            let envelope = 0.55 + 0.45 * (tau * 3.0 * t).sin();
            let voice = (tau * 200.0 * t).sin()
                + 0.6 * (tau * 700.0 * t).sin()
                + 0.4 * (tau * 1500.0 * t).sin()
                + 0.25 * (tau * 3000.0 * t).sin();
            0.25 * envelope * voice
        })
    }

    fn correlation(a: &[f32], b: &[f32]) -> f32 {
        let n = a.len() as f32;
        let mean_a = a.iter().sum::<f32>() / n;
        let mean_b = b.iter().sum::<f32>() / n;
        let (mut cov, mut var_a, mut var_b) = (0.0f32, 0.0f32, 0.0f32);
        for (x, y) in a.iter().zip(b) {
            cov += (x - mean_a) * (y - mean_b);
            var_a += (x - mean_a).powi(2);
            var_b += (y - mean_b).powi(2);
        }
        cov / (var_a.sqrt() * var_b.sqrt())
    }

    /// Plays `packets` through a fresh jitter buffer at one packet per 20 ms tick, leaving out
    /// the sequence numbers in `lost`. Returns each decoded or concealed slot by playout index.
    fn play_stream(packets: &[Bytes], lost: &[usize]) -> std::collections::HashMap<u64, (PlayoutResult, [f32; FRAME_SIZE_48K])> {
        let mut buffer = JitterBuffer::new().unwrap();
        let start = Instant::now();
        let arrive = |buffer: &mut JitterBuffer, seq: usize| {
            if lost.contains(&seq) {
                return;
            }
            let header = MediaHeader::new_audio(1, 1, seq as u16, seq as u32 * 20, false, false);
            buffer.push(&header, packets[seq].clone(), start + std::time::Duration::from_millis(seq as u64 * 20));
        };
        let mut played = std::collections::HashMap::new();
        for seq in 0..5 {
            arrive(&mut buffer, seq);
        }
        for tick in 5..packets.len() + 5 {
            if tick < packets.len() {
                arrive(&mut buffer, tick);
            }
            let slot = buffer.next_playout_seq;
            let mut out = [0.0f32; FRAME_SIZE_48K];
            let result = buffer.pop_frame(&mut out);
            if let (true, Some(slot)) = (matches!(result, PlayoutResult::Normal | PlayoutResult::Concealed), slot) {
                played.insert(slot, (result, out));
            }
        }
        played
    }

    /// Encoder used by the FEC tests. The production 5 % setting emits no LBRR for this
    /// signal at 24 kbps, so these tests assume a higher expected loss rate.
    fn fec_encoder() -> OpusVoiceEncoder {
        let mut encoder = OpusVoiceEncoder::new(24).unwrap();
        encoder.set_packet_loss_perc(20).unwrap();
        encoder
    }

    #[test]
    fn a_lost_frame_is_rebuilt_from_the_next_packet() {
        let frames: Vec<[f32; FRAME_SIZE_48K]> = (0..40).map(speech_like).collect();
        let mut encoder = fec_encoder();
        let packets: Vec<Bytes> = frames.iter().map(|frame| encoder.encode(frame).unwrap()).collect();

        let with_next = play_stream(&packets, &[25]);
        let (result, fec_frame) = &with_next[&25];
        assert_eq!(*result, PlayoutResult::Concealed);
        // Packet 26 is also missing here, so slot 25 has no FEC source and falls back to PLC.
        let plc_frame = &play_stream(&packets, &[25, 26])[&25].1;

        // Opus output trails its source by the codec lookahead. Find that delay from a clean
        // decode of the same stream, then compare the rebuilt frame with the source at that delay.
        let source: Vec<f32> = frames.iter().flat_map(|frame| frame.iter().copied()).collect();
        let source_at = |delay: usize| &source[25 * FRAME_SIZE_48K + delay..26 * FRAME_SIZE_48K + delay];
        let mut clean_decoder = OpusVoiceDecoder::new().unwrap();
        let mut clean = [0.0f32; FRAME_SIZE_48K];
        for packet in &packets[..=25] {
            clean_decoder.decode(packet, &mut clean).unwrap();
        }
        let delay = (0..=FRAME_SIZE_48K)
            .max_by(|&a, &b| correlation(&clean, source_at(a)).total_cmp(&correlation(&clean, source_at(b))))
            .unwrap();
        assert!(correlation(&clean, source_at(delay)) > 0.8, "clean decode must track the source");

        let fec_corr = correlation(fec_frame, source_at(delay));
        let plc_corr = correlation(plc_frame, source_at(delay));
        assert!(fec_corr > 0.7, "FEC-rebuilt frame correlates {fec_corr:.3} with the original");
        assert!(fec_corr > plc_corr, "FEC {fec_corr:.3} must beat PLC {plc_corr:.3}");
        assert_eq!(with_next[&26].0, PlayoutResult::Normal, "packet 26 must still decode normally");
    }

    #[test]
    fn two_lost_frames_fall_back_to_plc() {
        let frames: Vec<[f32; FRAME_SIZE_48K]> = (0..40).map(speech_like).collect();
        let mut encoder = fec_encoder();
        let packets: Vec<Bytes> = frames.iter().map(|frame| encoder.encode(frame).unwrap()).collect();

        let played = play_stream(&packets, &[25, 26]);
        assert_eq!(played[&25].0, PlayoutResult::Concealed, "slot 25 has no successor, so PLC");
        assert_eq!(played[&26].0, PlayoutResult::Concealed, "slot 26 is rebuilt from 27 or PLC");
        for slot in 25..=34u64 {
            assert!(played.contains_key(&slot), "slot {slot} missing: playout indexes must stay consecutive");
        }
        for slot in 27..=34u64 {
            assert_eq!(played[&slot].0, PlayoutResult::Normal, "slot {slot} must decode normally");
        }
        assert!(played.values().all(|(_, out)| out.iter().all(|sample| sample.is_finite())));
    }

    /// Stable arrivals every 20 ms keep the minimum two-frame depth.
    #[test]
    fn stable_arrivals_keep_the_minimum_depth() {
        let payload = opus_frame();
        let start = Instant::now();
        let mut buffer = JitterBuffer::new().unwrap();
        for seq in 0..200u16 {
            let header = MediaHeader::new_audio(1, 1, seq, seq as u32 * 20, false, false);
            buffer.push(&header, payload.clone(), start + std::time::Duration::from_millis(seq as u64 * 20));
        }
        assert_eq!(buffer.target_packets, MIN_BUFFER_PACKETS);
    }

    /// Wi-Fi-like arrivals: 0..=20 ms of jitter (mean 10 ms) and every tenth packet held back
    /// 60 ms. The 95th percentile of the recent jitter must reach at least four frames.
    #[test]
    fn wifi_jitter_with_sixty_millisecond_peaks_targets_four_frames() {
        let payload = opus_frame();
        let start = Instant::now();
        let mut buffer = JitterBuffer::new().unwrap();
        let mut arrivals: Vec<(u64, u16)> = (0..200u16)
            .map(|seq| {
                let jitter = (seq as u64 * 7) % 21;
                let peak = if seq % 10 == 9 { 60 } else { 0 };
                (seq as u64 * 20 + jitter + peak, seq)
            })
            .collect();
        arrivals.sort();
        for (at, seq) in arrivals {
            let header = MediaHeader::new_audio(1, 1, seq, seq as u32 * 20, false, false);
            buffer.push(&header, payload.clone(), start + std::time::Duration::from_millis(at));
        }
        assert!(buffer.target_packets >= 4, "target {} frames for Wi-Fi jitter", buffer.target_packets);
    }

    /// Playout every 20 ms with Wi-Fi-like arrivals: 0..=20 ms jitter (mean 10 ms) and every tenth
    /// packet held back 60 ms. Spikes beyond the current depth are still measured and raise the target.
    #[test]
    fn spikes_beyond_the_current_depth_still_raise_the_target() {
        let payload = opus_frame();
        let start = Instant::now();
        let mut buffer = JitterBuffer::new().unwrap();
        let mut out = [0.0f32; FRAME_SIZE_48K];
        let mut arrivals: Vec<(u64, u16)> = (0..300u16)
            .map(|seq| {
                let jitter = (seq as u64 * 7) % 21;
                let peak = if seq % 10 == 9 { 60 } else { 0 };
                (seq as u64 * 20 + jitter + peak, seq)
            })
            .collect();
        arrivals.sort();
        let mut next = 0;
        let mut deepest_target = 0;
        for tick in 0..340u64 {
            while next < arrivals.len() && arrivals[next].0 <= tick * 20 {
                let (at, seq) = arrivals[next];
                let header = MediaHeader::new_audio(1, 1, seq, seq as u32 * 20, false, false);
                buffer.push(&header, payload.clone(), start + std::time::Duration::from_millis(at));
                next += 1;
            }
            buffer.pop_frame(&mut out);
            deepest_target = deepest_target.max(buffer.target_packets);
        }
        assert!(deepest_target >= 4, "target reached only {deepest_target} packets under playout");
    }

    /// Target = ceil(p95 / 20 ms) + 1 frames over the 100-sample window, within 2..=10 packets.
    #[test]
    fn target_is_the_ceiling_of_p95_plus_one_frame_capped_at_two_hundred_ms() {
        let mut buffer = JitterBuffer::new().unwrap();
        let window_of = |sample_ms: f64, count: usize| {
            let mut buffer = JitterBuffer::new().unwrap();
            for _ in 0..count {
                buffer.record_jitter_sample(sample_ms);
            }
            buffer.target_from_window()
        };
        assert_eq!(window_of(0.0, 0), MIN_BUFFER_PACKETS, "empty window is the minimum");
        assert_eq!(window_of(20.0, 10), 2, "p95 20 ms -> ceil(1) + 1");
        assert_eq!(window_of(21.0, 10), 3, "p95 21 ms -> ceil(1.05) + 1");
        assert_eq!(window_of(60.0, 10), 4, "10 % of 60 ms peaks -> ceil(3) + 1");
        assert_eq!(window_of(500.0, 10), MAX_BUFFER_PACKETS, "the ceiling is 200 ms = 10 packets");
        // Five spikes (5 %) fill only the five largest ranks; p95 reads the sixth.
        assert_eq!(window_of(500.0, 5), MIN_BUFFER_PACKETS, "5 % spikes do not reach p95");
        buffer.record_jitter_sample(0.0);
        assert_eq!(buffer.target_from_window(), MIN_BUFFER_PACKETS);
    }

    fn opus_frame() -> Bytes {
        let mut encoder = OpusVoiceEncoder::new(64).unwrap();
        encoder.encode(&[0.1f32; FRAME_SIZE_48K]).unwrap()
    }

    fn push_seq(buffer: &mut JitterBuffer, seq: u16, silence: bool, payload: &Bytes) {
        let header = MediaHeader::new_audio(1, 1, seq, seq as u32 * 20, silence, false);
        buffer.push(&header, payload.clone(), Instant::now());
    }

    /// A packet arriving after its slot was played (or concealed) is useless and must not
    /// linger in the queue (AUD-022).
    #[test]
    fn test_late_packet_is_dropped() {
        let mut buffer = JitterBuffer::new().unwrap();
        let payload = opus_frame();
        let mut out = [0.0f32; FRAME_SIZE_48K];

        push_seq(&mut buffer, 10, false, &payload);
        push_seq(&mut buffer, 12, false, &payload);
        assert_eq!(buffer.pop_frame(&mut out), PlayoutResult::Normal); // 10
        assert_eq!(buffer.pop_frame(&mut out), PlayoutResult::Concealed); // 11 lost
        push_seq(&mut buffer, 11, false, &payload); // 11 arrives too late
        assert_eq!(buffer.buffered_len(), 1, "only 12 should remain queued");
    }

    /// The queue never grows beyond MAX_BUFFER_PACKETS, even if the sender runs ahead
    /// of playout (AUD-022).
    #[test]
    fn test_queue_is_bounded() {
        let mut buffer = JitterBuffer::new().unwrap();
        let payload = opus_frame();
        for seq in 0..50u16 {
            push_seq(&mut buffer, seq, false, &payload);
        }
        assert!(
            buffer.buffered_len() <= MAX_BUFFER_PACKETS,
            "queue holds {} packets",
            buffer.buffered_len()
        );
    }

    /// After a silence reset the next talk spurt is buffered again instead of playing
    /// the first packet immediately (AUD-022).
    #[test]
    fn test_reprimes_after_silence() {
        let mut buffer = JitterBuffer::new().unwrap();
        let payload = opus_frame();
        let mut out = [0.0f32; FRAME_SIZE_48K];

        push_seq(&mut buffer, 0, false, &payload);
        push_seq(&mut buffer, 1, true, &payload); // last packet of the spurt
        buffer.pop_frame(&mut out);
        buffer.pop_frame(&mut out);

        push_seq(&mut buffer, 30, false, &payload); // next spurt starts
        assert_eq!(buffer.pop_frame(&mut out), PlayoutResult::Buffering);
    }

    /// Packets arrive with 0..60 ms random delay. The buffer must grow its delay to absorb the
    /// jitter instead of declaring late packets lost (AUD-022).
    #[test]
    fn test_absorbs_random_network_delay() {
        let mut buffer = JitterBuffer::new().unwrap();
        let payload = opus_frame();
        let mut out = [0.0f32; FRAME_SIZE_48K];
        let start = Instant::now();

        // Deterministic pseudo-random delays in 0..=60 ms (LCG).
        let mut x: u64 = 42;
        let mut arrivals: Vec<(u64, u16)> = (0..250u16)
            .map(|seq| {
                x = x.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
                (seq as u64 * 20 + (x >> 33) % 61, seq)
            })
            .collect();
        arrivals.sort();

        let mut next = 0;
        for tick in 0..280u64 {
            let now_ms = tick * 20;
            while next < arrivals.len() && arrivals[next].0 <= now_ms {
                let (at, seq) = arrivals[next];
                let header = MediaHeader::new_audio(1, 1, seq, seq as u32 * 20, false, false);
                buffer.push(&header, payload.clone(), start + std::time::Duration::from_millis(at));
                next += 1;
            }
            buffer.pop_frame(&mut out);
        }
        assert!(buffer.loss_rate() < 0.05, "loss rate {:.2} with no real losses", buffer.loss_rate());
    }

    /// Capture pre-roll is intentional audio, not excess network backlog. Preserve it,
    /// while keeping queued audio within the documented 200 ms hard limit.
    #[test]
    fn test_preroll_latency_stays_within_the_hard_bound() {
        let mut buffer = JitterBuffer::new().unwrap();
        let payload = opus_frame();
        let mut out = [0.0f32; FRAME_SIZE_48K];

        for seq in 0..5u16 {
            push_seq(&mut buffer, seq, false, &payload);
        }
        // From now on one packet arrives and one is played every 20 ms.
        let mut deepest_after_settling = 0;
        for seq in 5..45u16 {
            buffer.pop_frame(&mut out);
            push_seq(&mut buffer, seq, false, &payload);
            if seq > 15 {
                deepest_after_settling = deepest_after_settling.max(buffer.buffered_len());
            }
        }
        assert!(deepest_after_settling <= MAX_BUFFER_PACKETS,
            "{deepest_after_settling} packets exceed the latency bound");
        assert_eq!(buffer.counters().0, 40, "every played packet has one slot");
        assert_eq!(buffer.next_playout_seq, Some(40), "no beginning/middle frames skipped");
    }

    /// Packets that never arrived must still show up as loss when a burst makes the buffer
    /// skip ahead past them.
    #[test]
    fn test_loss_before_a_skip_is_counted() {
        let mut buffer = JitterBuffer::new().unwrap();
        let payload = opus_frame();
        let mut out = [0.0f32; FRAME_SIZE_48K];
        for seq in [0u16, 1, 3, 4, 5, 6, 7] {
            push_seq(&mut buffer, seq, false, &payload); // 2 is lost
        }
        buffer.pop_frame(&mut out);
        buffer.pop_frame(&mut out); // the next slot (2) is the one actually missing
        assert!(buffer.loss_rate() > 0.0, "the missing packet was not counted");
    }

    #[test]
    fn single_packet_start_has_a_bounded_wait() {
        let mut buffer = JitterBuffer::new().unwrap();
        let payload = opus_frame();
        let mut out = [0.0; FRAME_SIZE_48K];
        push_seq(&mut buffer, 0, false, &payload);
        for _ in 0..MAX_PRIMING_FRAMES {
            assert_eq!(buffer.pop_frame(&mut out), PlayoutResult::Buffering);
        }
        assert_eq!(buffer.pop_frame(&mut out), PlayoutResult::Normal);
    }

    #[test]
    fn idle_recovery_rejects_old_packets_and_preserves_new_onset() {
        let mut buffer = JitterBuffer::new().unwrap();
        let payload = opus_frame();
        let mut out = [0.0; FRAME_SIZE_48K];
        push_seq(&mut buffer, 0, false, &payload);
        push_seq(&mut buffer, 1, false, &payload);
        buffer.pop_frame(&mut out);
        buffer.pop_frame(&mut out);
        for _ in 0..50 { buffer.pop_frame(&mut out); }
        assert_eq!(buffer.pop_frame(&mut out), PlayoutResult::Empty);
        push_seq(&mut buffer, 1, false, &payload); // already played
        assert_eq!(buffer.buffered_len(), 0);
        push_seq(&mut buffer, 3, false, &payload); // end marker 2 was lost
        push_seq(&mut buffer, 4, false, &payload);
        assert_eq!(buffer.pop_frame(&mut out), PlayoutResult::Normal);
        assert_eq!(buffer.next_playout_seq, Some(4));
    }

    #[test]
    fn continuing_packet_arrivals_keep_recovering_after_an_underrun() {
        let mut buffer = JitterBuffer::new().unwrap();
        let payload = opus_frame();
        let mut out = [0.0; FRAME_SIZE_48K];
        push_seq(&mut buffer, 0, false, &payload);
        push_seq(&mut buffer, 1, false, &payload);
        buffer.pop_frame(&mut out);
        buffer.pop_frame(&mut out);
        assert_eq!(buffer.pop_frame(&mut out), PlayoutResult::Concealed);
        for seq in 2..50 {
            push_seq(&mut buffer, seq, false, &payload);
            let result = buffer.pop_frame(&mut out);
            if seq > 3 { assert_eq!(result, PlayoutResult::Normal); }
        }
    }

    #[test]
    fn lossy_jittery_stream_ends_in_silence_without_an_end_marker() {
        for seed in 1..=8u64 {
            let mut random = seed;
            let mut encoder = OpusVoiceEncoder::new(64).unwrap();
            let mut buffer = JitterBuffer::new().unwrap();
            let start = Instant::now();
            let mut arrivals = Vec::new();
            for seq in 0..250u16 {
                let frame = std::array::from_fn(|i| {
                    let t = (seq as usize * FRAME_SIZE_48K + i) as f32 / 48_000.0;
                    0.2 * (t * 220.0 * 2.0 * std::f32::consts::PI).sin()
                });
                let payload = encoder.encode(&frame).unwrap();
                random = random.wrapping_mul(6364136223846793005).wrapping_add(1);
                if (random >> 32) % 100 < 5 { continue; }
                let delay = (random >> 40) % 61;
                arrivals.push((seq as u64 * 20 + delay, seq, payload));
            }
            arrivals.sort_by_key(|packet| packet.0);
            let mut next = 0;
            let mut normal = 0;
            let mut out = [0.0; FRAME_SIZE_48K];
            for tick in 0..300u64 {
                while next < arrivals.len() && arrivals[next].0 <= tick * 20 {
                    let (at, seq, payload) = &arrivals[next];
                    buffer.push(&MediaHeader::new_audio(1, 1, *seq, *seq as u32 * 20, false, false),
                        payload.clone(), start + std::time::Duration::from_millis(*at));
                    next += 1;
                }
                let result = buffer.pop_frame(&mut out);
                if result == PlayoutResult::Normal { normal += 1; }
                assert!(out.iter().all(|sample| sample.is_finite()));
                assert!(buffer.buffered_len() <= MAX_BUFFER_PACKETS);
                if tick >= 280 {
                    assert_eq!(result, PlayoutResult::Empty, "seed={seed}, tick={tick}");
                    assert!(out.iter().all(|sample| *sample == 0.0));
                }
            }
            assert!(normal >= 210, "seed={seed}: only {normal}/250 frames decoded normally");
        }
    }

    #[test]
    fn hard_bound_accounts_for_skipped_slots_and_real_losses() {
        let payload = opus_frame();
        let mut buffer = JitterBuffer::new().unwrap();
        for seq in 0..50 { push_seq(&mut buffer, seq, false, &payload); }
        assert_eq!(buffer.counters(), (44, 0), "discarded real packets are counted as played");
        let mut buffer = JitterBuffer::new().unwrap();
        push_seq(&mut buffer, 0, false, &payload);
        for seq in 10..=16 { push_seq(&mut buffer, seq, false, &payload); }
        assert_eq!(buffer.counters(), (11, 9), "missing slots 1 through 9 are still losses");
    }

    #[test]
    fn previous_cycle_packet_before_sequence_origin_is_ignored() {
        let mut buffer = JitterBuffer::new().unwrap();
        let payload = opus_frame();
        let mut out = [0.0; FRAME_SIZE_48K];
        push_seq(&mut buffer, 0, false, &payload);
        push_seq(&mut buffer, u16::MAX, false, &payload);
        push_seq(&mut buffer, 1, false, &payload);
        assert_eq!(buffer.buffered_len(), 2, "pre-origin packet is not a future packet");
        assert_eq!(buffer.pop_frame(&mut out), PlayoutResult::Normal);
        assert_eq!(buffer.pop_frame(&mut out), PlayoutResult::Normal);
        assert_eq!(buffer.next_playout_seq, Some(2));
    }
}
