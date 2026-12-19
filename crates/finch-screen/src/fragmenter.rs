//! H.264 video frame fragmentation and receiver reassembly.
//!
//! - IDR keyframes are sent over QUIC Uni-Streams with a 20-byte `MediaHeader`.
//! - Delta (P) frames are sliced into fragments up to 1160 bytes and sent over QUIC Datagrams.
//! - The receiver assembles fragments within a 40ms timeout and drops intermediate
//!   delta frames while awaiting an incoming keyframe stream.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use bytes::{Bytes, BytesMut};
use finch_protocol::media::{MediaHeader, MediaPacket, MAX_DATAGRAM_PAYLOAD};

/// Default timeout for waiting for all fragments of a delta frame (40 ms).
pub const DELTA_FRAME_TIMEOUT: Duration = Duration::from_millis(40);

/// An assembled video frame ready to be passed to WebCodecs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AssembledFrame {
    pub frame_id: u16,
    pub is_keyframe: bool,
    pub timestamp: u32,
    pub data: Bytes,
}

/// Slices an encoded H.264 P-frame into datagram-sized media packets.
///
/// Returns no packets for an empty frame or one that needs more than 255 fragments (the
/// header's fragment count is a `u8`); use [`slice_p_frame_with_chunk`] to tell them apart.
pub fn slice_p_frame(
    channel_id: u32,
    sender_peer_id: u32,
    sequence_start: u16,
    frame_id: u16,
    timestamp: u32,
    frame_data: &[u8],
    is_e2ee: bool,
) -> Vec<MediaPacket> {
    slice_p_frame_with_chunk(
        channel_id,
        sender_peer_id,
        sequence_start,
        frame_id,
        timestamp,
        frame_data,
        is_e2ee,
        MAX_DATAGRAM_PAYLOAD,
    )
    .unwrap_or_default()
}

/// Like [`slice_p_frame`] with a caller-chosen payload size per datagram.
///
/// `None` when the frame would need more than 255 fragments (or `chunk_size` is zero), so the
/// fragment count in the header can never silently wrap.
#[allow(clippy::too_many_arguments)]
pub fn slice_p_frame_with_chunk(
    channel_id: u32,
    sender_peer_id: u32,
    sequence_start: u16,
    frame_id: u16,
    timestamp: u32,
    frame_data: &[u8],
    is_e2ee: bool,
    chunk_size: usize,
) -> Option<Vec<MediaPacket>> {
    if chunk_size == 0 {
        return None;
    }
    if frame_data.is_empty() {
        return Some(Vec::new());
    }

    let total_fragments = u8::try_from(frame_data.len().div_ceil(chunk_size)).ok()?;
    let mut packets = Vec::with_capacity(total_fragments as usize);

    for (i, chunk) in frame_data.chunks(chunk_size).enumerate() {
        let seq = sequence_start.wrapping_add(i as u16);
        let header = MediaHeader::new_video_delta(
            channel_id,
            sender_peer_id,
            seq,
            timestamp,
            frame_id,
            i as u8,
            total_fragments,
            is_e2ee,
        );

        packets.push(MediaPacket::new(header, Bytes::copy_from_slice(chunk)));
    }

    Some(packets)
}

/// A legacy viewer rejects index 255 (the largest valid index is 254).
/// Keep data packets independently usable, including when the repair is lost.
pub const REPAIR_INDEX: u8 = u8::MAX;
pub const REPAIR_PREFIX: usize = 4;
pub const MIN_REPAIR_FRAGMENTS: usize = 2;

pub fn is_repair(header: &MediaHeader, payload: &[u8]) -> bool {
    header.fragment_index == REPAIR_INDEX
        && header.total_fragments as usize >= MIN_REPAIR_FRAGMENTS
        && payload.len() > REPAIR_PREFIX
        && payload.len() <= MAX_DATAGRAM_PAYLOAD
        && payload.starts_with(b"F1")
        && (1..=payload.len() - REPAIR_PREFIX).contains(&(u16::from_be_bytes([payload[2], payload[3]]) as usize))
}

/// XOR one padded block per frame. Include the final data block's exact length.
pub fn append_repair(packets: &mut Vec<MediaPacket>) {
    if packets.len() < MIN_REPAIR_FRAGMENTS { return; }
    let width = packets[0].payload.len();
    if width + REPAIR_PREFIX > MAX_DATAGRAM_PAYLOAD { return; }
    let last = &packets[packets.len() - 1];
    let mut header = last.header;
    header.fragment_index = REPAIR_INDEX;
    header.sequence = header.sequence.wrapping_add(1);
    let mut data = vec![0; REPAIR_PREFIX + width];
    data[..2].copy_from_slice(b"F1");
    data[2..4].copy_from_slice(&(last.payload.len() as u16).to_be_bytes());
    for packet in packets.iter() {
        for (dst, byte) in data[REPAIR_PREFIX..].iter_mut().zip(&packet.payload) {
            *dst ^= byte;
        }
    }
    packets.push(MediaPacket::new(header, Bytes::from(data)));
}

/// State for a frame currently being assembled on the receiver.
struct PendingFrame {
    total_fragments: u8,
    received_count: u8,
    fragments: Vec<Option<Bytes>>,
    repair: Option<Bytes>,
    first_received_at: Instant,
    timestamp: u32,
}

impl PendingFrame {
    fn repair_one(&mut self) {
        if self.received_count != self.total_fragments - 1 { return; }
        let Some(repair) = self.repair.take() else { return };
        let tail = u16::from_be_bytes([repair[2], repair[3]]) as usize;
        let mut recovered = repair[REPAIR_PREFIX..].to_vec();
        let last = self.fragments.len() - 1;
        let mut missing = None;
        for (index, slot) in self.fragments.iter().enumerate() {
            let Some(bytes) = slot else { missing = Some(index); continue };
            if bytes.len() != if index == last { tail } else { recovered.len() } { return; }
            for (dst, byte) in recovered.iter_mut().zip(bytes) { *dst ^= byte; }
        }
        if let Some(index) = missing {
            if index == last { recovered.truncate(tail); }
            self.fragments[index] = Some(Bytes::from(recovered));
            self.received_count += 1;
        }
    }
}

/// Receiver-side frame assembler with keyframe-blocking synchronization.
pub struct FrameAssembler {
    /// Pending delta frames indexed by frame_id.
    pending_frames: HashMap<u16, PendingFrame>,
    /// Set to true while an incoming Uni-Stream keyframe is being read.
    waiting_for_keyframe: bool,
    /// Last received keyframe frame_id.
    last_keyframe_id: Option<u16>,
}

impl Default for FrameAssembler {
    fn default() -> Self {
        Self::new()
    }
}

impl FrameAssembler {
    pub fn new() -> Self {
        Self {
            pending_frames: HashMap::new(),
            waiting_for_keyframe: false,
            last_keyframe_id: None,
        }
    }

    /// Called when the receiver detects an incoming QUIC Uni-Stream carrying a keyframe.
    /// Sets the blocking flag so arriving delta frames are discarded until the IDR is ready.
    pub fn on_keyframe_stream_started(&mut self) {
        self.waiting_for_keyframe = true;
        // Clear any old pending delta frames since they cannot be decoded without the new IDR
        self.pending_frames.clear();
    }

    /// Called when a complete keyframe has been received from the Uni-Stream.
    pub fn on_keyframe_received(
        &mut self,
        frame_id: u16,
        timestamp: u32,
        keyframe_data: Bytes,
    ) -> AssembledFrame {
        self.waiting_for_keyframe = false;
        self.last_keyframe_id = Some(frame_id);
        self.pending_frames.clear();

        AssembledFrame {
            frame_id,
            is_keyframe: true,
            timestamp,
            data: keyframe_data,
        }
    }

    /// Process an incoming delta frame fragment from a datagram.
    /// Returns `Some(AssembledFrame)` when all fragments for the frame have arrived.
    pub fn push_fragment(
        &mut self,
        header: &MediaHeader,
        payload: Bytes,
        now: Instant,
    ) -> Option<AssembledFrame> {
        // Drop deltas if we are currently awaiting a keyframe
        if self.waiting_for_keyframe {
            return None;
        }

        // If this delta frame has an older frame_id than our current keyframe, drop it
        if let Some(key_id) = self.last_keyframe_id {
            let delta = header.frame_id.wrapping_sub(key_id) as i16;
            if delta < 0 {
                return None;
            }
        }

        let total = header.total_fragments;
        let index = header.fragment_index as usize;

        let repair = is_repair(header, &payload);
        if total == 0 || (index >= total as usize && !repair) {
            return None;
        }

        // Single-fragment frame optimization
        if total == 1 {
            return Some(AssembledFrame {
                frame_id: header.frame_id,
                is_keyframe: false,
                timestamp: header.timestamp,
                data: payload,
            });
        }

        let pending = self
            .pending_frames
            .entry(header.frame_id)
            .or_insert_with(|| PendingFrame {
                total_fragments: total,
                received_count: 0,
                fragments: vec![None; total as usize],
                repair: None,
                first_received_at: now,
                timestamp: header.timestamp,
            });

        if total != pending.total_fragments || pending.timestamp != header.timestamp {
            return None;
        }
        if repair {
            pending.repair.get_or_insert(payload);
        } else if pending.fragments[index].is_none() {
            pending.fragments[index] = Some(payload);
            pending.received_count += 1;
        }

        pending.repair_one();
        // Check if all fragments arrived
        if pending.received_count == pending.total_fragments
            && let Some(mut complete) = self.pending_frames.remove(&header.frame_id)
        {
            let total_size: usize = complete
                .fragments
                .iter()
                .map(|f| f.as_ref().map(|b| b.len()).unwrap_or(0))
                .sum();

            let mut assembled = BytesMut::with_capacity(total_size);
            for b in complete.fragments.drain(..).flatten() {
                assembled.extend_from_slice(&b);
            }

            return Some(AssembledFrame {
                frame_id: header.frame_id,
                is_keyframe: false,
                timestamp: complete.timestamp,
                data: assembled.freeze(),
            });
        }

        None
    }

    /// Prune incomplete frames older than `timeout`.
    /// Returns the frame_ids of dropped frames so a RequestKeyframe can be sent.
    pub fn prune_stale(&mut self, now: Instant, timeout: Duration) -> Vec<u16> {
        let mut dropped = Vec::new();

        self.pending_frames.retain(|&frame_id, frame| {
            if now.duration_since(frame.first_received_at) > timeout {
                dropped.push(frame_id);
                false
            } else {
                true
            }
        });

        dropped
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repair_covers_short_deltas_and_rejects_bad_lengths() {
        let data: Vec<_> = (0..1781).map(|i| (i % 253) as u8).collect();
        let mut packets = slice_p_frame_with_chunk(1, 10, 65534, 1, 42, &data, false, 900).unwrap();
        append_repair(&mut packets);
        assert_eq!(packets.len(), 3);
        let packet = &packets[2];
        assert_eq!(packet.header.sequence, 0);
        let mut broken = packet.payload.to_vec();
        broken[2..4].copy_from_slice(&901u16.to_be_bytes());
        assert!(!is_repair(&packet.header, &broken));
        let mut assembler = FrameAssembler::new();
        let t = Instant::now();
        assert!(assembler.push_fragment(&packet.header, packet.payload.clone(), t).is_none());
        let frame = assembler.push_fragment(&packets[1].header, packets[1].payload.clone(), t).unwrap();
        assert_eq!(frame.data.as_ref(), data);
    }

    #[test]
    fn test_slice_and_reassemble() {
        let mut assembler = FrameAssembler::new();
        let payload = vec![0x42u8; 3000]; // 3000 bytes => 3 fragments of max 1160 (1160 + 1160 + 680)

        let packets = slice_p_frame(1, 10, 100, 5, 90_000, &payload, false);
        assert_eq!(packets.len(), 3);
        assert_eq!(packets[0].header.total_fragments, 3);
        assert_eq!(packets[0].header.fragment_index, 0);
        assert_eq!(packets[1].header.fragment_index, 1);
        assert_eq!(packets[2].header.fragment_index, 2);

        let now = Instant::now();
        // Send fragment 1 first (out of order)
        let res1 = assembler.push_fragment(&packets[1].header, packets[1].payload.clone(), now);
        assert!(res1.is_none());

        // Send fragment 0
        let res2 = assembler.push_fragment(&packets[0].header, packets[0].payload.clone(), now);
        assert!(res2.is_none());

        // Send fragment 2 (completes frame)
        let res3 = assembler.push_fragment(&packets[2].header, packets[2].payload.clone(), now);
        assert!(res3.is_some());

        let assembled = res3.unwrap();
        assert_eq!(assembled.frame_id, 5);
        assert!(!assembled.is_keyframe);
        assert_eq!(assembled.data.len(), 3000);
        assert_eq!(&assembled.data[..], &payload[..]);
    }

    #[test]
    fn test_keyframe_blocking() {
        let mut assembler = FrameAssembler::new();
        let packets = slice_p_frame(1, 10, 100, 5, 90_000, &[1, 2, 3], false);

        // A keyframe stream has started
        assembler.on_keyframe_stream_started();

        // Arriving delta frame should be dropped while awaiting keyframe
        let res = assembler.push_fragment(&packets[0].header, packets[0].payload.clone(), Instant::now());
        assert!(res.is_none());

        // Now keyframe arrives
        let kf = assembler.on_keyframe_received(6, 90_033, Bytes::from_static(&[0x00, 0x00, 0x00, 0x01, 0x67]));
        assert!(kf.is_keyframe);
        assert_eq!(kf.frame_id, 6);

        // Subsequent delta with frame_id >= 6 should be accepted
        let packets_next = slice_p_frame(1, 10, 105, 7, 90_066, &[4, 5, 6], false);
        let res2 = assembler.push_fragment(&packets_next[0].header, packets_next[0].payload.clone(), Instant::now());
        assert!(res2.is_some());
        assert_eq!(res2.unwrap().frame_id, 7);
    }
}
