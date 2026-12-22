//! Selective Forwarding Unit (SFU) router.
//!
//! Validates incoming datagrams and uni-streams, checks room membership,
//! rewrites `sender_peer_id` to prevent spoofing, and fans out media to subscribers.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use bytes::{Bytes, BytesMut};
use finch_protocol::media::{MediaHeader, MediaType, MEDIA_HEADER_SIZE};

use crate::health::TRAFFIC;
use crate::limits::MediaRateLimiter;
use crate::session::{ClientSession, SessionManager};

/// A session whose datagrams go to the wrong voice channel is logged at most once per this interval.
const WRONG_CHANNEL_LOG_INTERVAL: Duration = Duration::from_secs(10);

/// Rate-limits a log line that one session can produce for every datagram it sends. It lives on the
/// session (`ClientSession::wrong_channel_warn`), so it is dropped together with the session: there is
/// no table of peers to prune.
#[derive(Debug)]
pub struct WarnThrottle {
    origin: Instant,
    /// Time of the last logged line in milliseconds after `origin`, plus one; 0 when nothing was logged.
    last_logged_plus_one: AtomicU64,
}

impl Default for WarnThrottle {
    fn default() -> Self {
        Self { origin: Instant::now(), last_logged_plus_one: AtomicU64::new(0) }
    }
}

impl WarnThrottle {
    /// `true` when a line may be logged now (none logged yet, or `interval` has passed since the last
    /// one). A `true` answer starts the next interval. Lock-free: safe on the datagram path.
    pub fn allow(&self, now: Instant, interval: Duration) -> bool {
        let now_ms = u64::try_from(now.saturating_duration_since(self.origin).as_millis()).unwrap_or(u64::MAX);
        let interval_ms = u64::try_from(interval.as_millis()).unwrap_or(u64::MAX);
        let mut stored = self.last_logged_plus_one.load(Ordering::Relaxed);
        loop {
            if stored != 0 && now_ms < (stored - 1).saturating_add(interval_ms) {
                return false;
            }
            match self.last_logged_plus_one.compare_exchange_weak(
                stored,
                now_ms.saturating_add(1),
                Ordering::Relaxed,
                Ordering::Relaxed,
            ) {
                Ok(_) => return true,
                Err(actual) => stored = actual,
            }
        }
    }
}

/// Hand one datagram to a receiver and count it: bytes out, or a drop when it could not be sent.
fn forward_datagram(connection: &quinn::Connection, datagram: Bytes) {
    let len = datagram.len() as u64;
    if connection.send_datagram(datagram).is_ok() {
        TRAFFIC.bytes_out.fetch_add(len, Ordering::Relaxed);
    } else {
        TRAFFIC.datagrams_dropped.fetch_add(1, Ordering::Relaxed);
    }
}

/// Charge a keyframe to a participant's keyframe bucket; `false` when it is over the limit.
fn admit_keyframe(budget: &Mutex<MediaRateLimiter>, bytes: usize) -> bool {
    budget
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .allow_keyframe(Instant::now(), bytes)
}

/// Charge `bytes` to a participant's media budget; `false` when it is over the limit.
fn admit(budget: &Mutex<MediaRateLimiter>, bytes: usize) -> bool {
    budget
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .allow(Instant::now(), bytes)
}

/// Bound the whole send, including waiting for stream credit and acknowledgement. Dropping a
/// Quinn writer implicitly finishes it, so an abandoned send must explicitly reset its buffers.
async fn send_keyframe(connection: &quinn::Connection, header: &[u8; MEDIA_HEADER_SIZE], payload: Bytes) -> bool {
    // Expire stale reliable IDRs before they spend seconds competing with
    // their successors. The viewer still has time to request a replacement.
    let deadline = tokio::time::Instant::now() + Duration::from_millis(950);
    let Ok(Ok(mut stream)) = tokio::time::timeout_at(deadline, connection.open_uni()).await else { return false };
    let result = tokio::time::timeout_at(deadline, async {
        stream.write_all(header).await.ok()?;
        // Bytes owns the read permit. Quinn retains its slices without copying the body, so the
        // same global budget also covers queued and unacknowledged data for every recipient.
        stream.write_chunk(payload).await.ok()?;
        stream.finish().ok()?;
        matches!(stream.stopped().await, Ok(None)).then_some(())
    }).await;
    if matches!(result, Ok(Some(()))) {
        true
    } else {
        let _ = stream.reset(0u32.into());
        false
    }
}

/// Screen media must belong to the sender's active share. Server mute also silences screen audio.
fn may_send(header: &MediaHeader, sender: &ClientSession) -> bool {
    header.media_type == MediaType::Audio
        || (sender.sharing_screen && header.screen_epoch() == sender.screen_epoch
            && (header.media_type != MediaType::ScreenAudio || !sender.server_muted))
}

/// SFU Media Router.
#[derive(Clone)]
pub struct SfuRouter {
    sessions: SessionManager,
}

impl SfuRouter {
    pub fn new(sessions: SessionManager) -> Self {
        Self { sessions }
    }

    /// Route an incoming media datagram. Taken by value so the sender-id rewrite can reuse its buffer.
    pub async fn route_datagram(&self, datagram: Bytes, auth_peer_id: u32) {
        TRAFFIC.bytes_in.fetch_add(datagram.len() as u64, Ordering::Relaxed);

        let header = MediaHeader::from_slice(&datagram).ok();
        let (voice_channel, sending_muted, generation, budget) = {
            let Some(sender) = self.sessions.sessions.get(&auth_peer_id) else {
                TRAFFIC.datagrams_dropped.fetch_add(1, Ordering::Relaxed);
                return;
            };
            // A datagram the sender may not send at all spends no budget.
            if header.as_ref().is_some_and(|header| !may_send(header, &sender)) {
                TRAFFIC.datagrams_dropped.fetch_add(1, Ordering::Relaxed);
                return;
            }
            (sender.current_voice_channel, sender.muted || sender.server_muted, sender.screen_generation, sender.media.clone())
        };

        // The participant's media budget (bytes and datagrams per second) is charged for every
        // datagram it sends that may be sent, malformed ones included, before anything is routed.
        if !admit(&budget, datagram.len()) {
            TRAFFIC.datagrams_dropped.fetch_add(1, Ordering::Relaxed);
            return;
        }

        let Some(header) = header else {
            // Too short, or an unknown media type: there is nothing to route.
            TRAFFIC.datagrams_dropped.fetch_add(1, Ordering::Relaxed);
            return;
        };

        // 1. Validate that the sender is in the room specified in the header
        if voice_channel != Some(header.channel_id) {
            let may_log = self
                .sessions
                .sessions
                .get(&auth_peer_id)
                .is_some_and(|s| s.wrong_channel_warn.allow(Instant::now(), WRONG_CHANNEL_LOG_INTERVAL));
            if may_log {
                tracing::warn!(
                    "Peer {auth_peer_id} attempted to send to channel {} but is in {:?}",
                    header.channel_id,
                    voice_channel
                );
            }
            TRAFFIC.datagrams_dropped.fetch_add(1, Ordering::Relaxed);
            return;
        }

        // A muted microphone sends no voice; the sound of a shared screen is a separate stream.
        if sending_muted && header.media_type == MediaType::Audio {
            return;
        }

        // 2. Rewrite sender_peer_id to the verified auth_peer_id. The datagram's own buffer is
        // reused when nothing else holds it; a shared buffer is copied.
        let mut rewritten = match datagram.try_into_mut() {
            Ok(buffer) => buffer,
            Err(shared) => BytesMut::from(&shared[..]),
        };
        if MediaHeader::overwrite_sender_peer_id(&mut rewritten, auth_peer_id).is_err() {
            TRAFFIC.datagrams_dropped.fetch_add(1, Ordering::Relaxed);
            return;
        }
        let datagram_bytes = rewritten.freeze();

        // 3. Routing according to media type
        let room = match self.sessions.voice_rooms.get(&header.channel_id) {
            Some(r) => r,
            None => return,
        };

        match header.media_type {
            MediaType::Audio => {
                // Broadcast to all participants in this voice channel except sender and deafened users
                for &target_peer_id in &room.participants {
                    if target_peer_id == auth_peer_id {
                        continue;
                    }
                    if let Some(target_session) = self.sessions.sessions.get(&target_peer_id)
                        && !target_session.deafened
                    {
                        forward_datagram(&target_session.connection, datagram_bytes.clone());
                    }
                }
            }
            MediaType::VideoDelta | MediaType::ScreenAudio => {
                if let Some(viewers) = room.screen_subscribers.get(&auth_peer_id) {
                    // Validate again under the subscriber map guard in case the share changed
                    // after the initial sender snapshot.
                    let current = self.sessions.sessions.get(&auth_peer_id).is_some_and(|sender| {
                        sender.screen_generation == generation
                            && sender.current_voice_channel == Some(header.channel_id)
                            && may_send(&header, &sender)
                    });
                    if !current {
                        TRAFFIC.datagrams_dropped.fetch_add(1, Ordering::Relaxed);
                        return;
                    }
                    for &viewer_peer_id in viewers {
                        if let Some(viewer_session) = self.sessions.sessions.get(&viewer_peer_id) {
                            forward_datagram(&viewer_session.connection, datagram_bytes.clone());
                        }
                    }
                }
            }
            MediaType::VideoKey => {
                // VideoKey is handled via Uni-Streams (route_uni_keyframe)
            }
        }
    }

    /// Identify the share active when a keyframe stream is accepted.
    pub fn active_share_generation(&self, auth_peer_id: u32) -> Option<u64> {
        let sender = self.sessions.sessions.get(&auth_peer_id)?;
        sender.sharing_screen.then_some(sender.screen_generation)
    }

    /// Capture the active share before reading the IDR body, if it has viewers.
    pub fn keyframe_generation(&self, auth_peer_id: u32, header: &MediaHeader) -> Option<u64> {
        if header.media_type != MediaType::VideoKey {
            return None;
        }
        let room = self.sessions.voice_rooms.get(&header.channel_id)?;
        if room.screen_subscribers.get(&auth_peer_id)?.is_empty() {
            return None;
        }
        let sender = self.sessions.sessions.get(&auth_peer_id)?;
        (sender.current_voice_channel == Some(header.channel_id) && may_send(header, &sender))
            .then_some(sender.screen_generation)
    }

    /// Forward an IDR keyframe received on a Uni-Stream to all subscribed viewers. The keyframe is
    /// charged to the sender's keyframe bucket, and only when somebody is watching: nothing sent,
    /// nothing charged. Datagram budgets are not touched.
    pub async fn route_uni_keyframe(
        &self,
        auth_peer_id: u32,
        generation: u64,
        header: &MediaHeader,
        payload: Bytes,
    ) {
        let room = match self.sessions.voice_rooms.get(&header.channel_id) {
            Some(r) => r,
            None => return,
        };

        if let Some(viewers) = room.screen_subscribers.get(&auth_peer_id).filter(|viewers| !viewers.is_empty()) {
            // The body may have finished after a stop and restart. Check the generation while
            // holding the room guard so the viewer set cannot switch to the new share mid-check.
            let budget = self.sessions.sessions.get(&auth_peer_id).and_then(|sender| {
                (sender.screen_generation == generation
                    && sender.current_voice_channel == Some(header.channel_id)
                    && may_send(header, &sender))
                    .then(|| sender.media.clone())
            });
            let Some(budget) = budget else {
                TRAFFIC.datagrams_dropped.fetch_add(1, Ordering::Relaxed);
                return;
            };
            if !admit_keyframe(&budget, MEDIA_HEADER_SIZE + payload.len()) {
                TRAFFIC.datagrams_dropped.fetch_add(1, Ordering::Relaxed);
                return;
            }
            let mut stamped_header = *header;
            stamped_header.sender_peer_id = auth_peer_id;
            let header_bytes = stamped_header.to_bytes();

            for &viewer_peer_id in viewers {
                if let Some(viewer_session) = self.sessions.sessions.get(&viewer_peer_id) {
                    let conn = viewer_session.connection.clone();
                    let h_bytes = header_bytes;
                    let p_bytes = payload.clone();

                    tokio::spawn(async move {
                        let len = (h_bytes.len() + p_bytes.len()) as u64;
                        let started = Instant::now();
                        let sent = send_keyframe(&conn, &h_bytes, p_bytes).await;
                        static SLOW_KEY: std::sync::LazyLock<WarnThrottle> = std::sync::LazyLock::new(WarnThrottle::default);
                        if started.elapsed() >= Duration::from_millis(250)
                            && SLOW_KEY.allow(Instant::now(), Duration::from_secs(5))
                        {
                            let path = conn.stats().path;
                            tracing::warn!(
                                key_ms = started.elapsed().as_millis() as u64, sent, len,
                                rtt_ms = conn.rtt().as_millis() as u64, cwnd = path.cwnd,
                                lost_packets = path.lost_packets, sent_packets = path.sent_packets,
                                available = conn.datagram_send_buffer_space(),
                                "Slow screen keyframe delivery"
                            );
                        }
                        if sent {
                            TRAFFIC.bytes_out.fetch_add(len, Ordering::Relaxed);
                        } else {
                            TRAFFIC.datagrams_dropped.fetch_add(1, Ordering::Relaxed);
                        }
                    });
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn restarted_share_drops_in_flight_keyframes_and_stale_screen_datagrams() -> anyhow::Result<()> {
        let (_server, _client, outbound, viewer) = crate::quic::tests::keyframe_connection_pair(8192).await?;
        let sessions = SessionManager::new();
        let room = 1;
        let sharer_peer = 1;
        let previous_viewer = 2;
        let next_viewer = 3;
        for peer_id in [sharer_peer, previous_viewer, next_viewer] {
            let user_id = uuid::Uuid::new_v4();
            let (control_tx, _) = tokio::sync::mpsc::channel(8);
            sessions.register_session(ClientSession {
                token_id: String::new(), user_id, peer_id, username: "test".into(), role: "member".into(),
                current_voice_channel: None, muted: false, deafened: false, server_muted: false,
                sharing_screen: false, screen_epoch: 0, screen_generation: 0,
                supports_voice_extensions: true, client_level: 0, activity: None, last_activity_update: None,
                connection: outbound.clone(), control_tx, media: sessions.media_budget(user_id),
                wrong_channel_warn: Default::default(),
            });
            sessions.join_voice(peer_id, room);
        }
        let router = SfuRouter::new(sessions.clone());
        let header = MediaHeader::new_video_key(room, 0, 0, 0, 0, false);
        assert_eq!(sessions.start_screen_share(sharer_peer, 0), Some(room));
        sessions.subscribe_screen(previous_viewer, sharer_peer);
        let old_generation = router.keyframe_generation(sharer_peer, &header).unwrap();

        // The sender stops and restarts while the server is reading the original IDR body.
        // Legacy senders use zero for both wire epochs.
        assert!(sessions.set_sharing(sharer_peer, false));
        sessions.clear_screen_subscriptions(room, sharer_peer);
        assert_eq!(sessions.start_screen_share(sharer_peer, 0), Some(room));
        sessions.subscribe_screen(next_viewer, sharer_peer);
        let new_generation = router.keyframe_generation(sharer_peer, &header).unwrap();
        assert_ne!(old_generation, new_generation);
        router.route_uni_keyframe(sharer_peer, old_generation, &header, Bytes::from_static(b"old")).await;
        assert!(tokio::time::timeout(Duration::from_millis(100), viewer.accept_uni()).await.is_err());
        router.route_uni_keyframe(sharer_peer, new_generation, &header, Bytes::from_static(b"new")).await;
        let mut stream = tokio::time::timeout(Duration::from_secs(2), viewer.accept_uni()).await??;
        assert_eq!(&stream.read_to_end(8192).await?[MEDIA_HEADER_SIZE..], b"new");

        assert_eq!(sessions.start_screen_share(sharer_peer, 7), Some(room));
        assert!(router.keyframe_generation(sharer_peer, &header).is_none());
        for media_type in [MediaType::VideoDelta, MediaType::ScreenAudio] {
            let mut datagram_header = MediaHeader { media_type, ..header };
            let old = finch_protocol::media::MediaPacket::new(datagram_header, Bytes::from_static(b"old"));
            router.route_datagram(old.encode(), sharer_peer).await;
            datagram_header.set_screen_epoch(7);
            let current = finch_protocol::media::MediaPacket::new(datagram_header, Bytes::from_static(b"current"));
            router.route_datagram(current.encode(), sharer_peer).await;
            let bytes = tokio::time::timeout(Duration::from_secs(2), viewer.read_datagram()).await??;
            let received = finch_protocol::media::MediaPacket::parse(bytes)?;
            assert_eq!(received.header.sender_peer_id, sharer_peer);
            assert_eq!(received.header.media_type, media_type);
            assert_eq!(received.header.screen_epoch(), 7);
            assert_eq!(&received.payload[..], b"current");
        }
        assert!(tokio::time::timeout(Duration::from_millis(100), viewer.read_datagram()).await.is_err());
        Ok(())
    }

    #[tokio::test]
    async fn a_stalled_keyframe_viewer_is_reset_and_releases_the_body_budget() -> anyhow::Result<()> {
        let gate = std::sync::Arc::new(tokio::sync::Semaphore::new(1));
        let payload = crate::quic::tests::test_keyframe_body(gate.clone(), vec![7; 4096]).await?;
        let (_server, _client, sender, viewer) = crate::quic::tests::keyframe_connection_pair(64).await?;
        let header = [0; MEDIA_HEADER_SIZE];
        let sending_connection = sender.clone();
        let sending = tokio::spawn(async move { send_keyframe(&sending_connection, &header, payload).await });
        let mut receive = tokio::time::timeout(Duration::from_secs(3), viewer.accept_uni()).await??;
        // The viewer stays connected and acknowledges packets, but does not consume the stream.
        // Its tiny stream window makes the body writer block instead of buffering the full frame.
        let sent = tokio::time::timeout(Duration::from_secs(3), sending).await??;
        assert!(!sent, "a flow-control-blocked keyframe must expire");
        assert_eq!(gate.available_permits(), 1, "reset must release the queued body, including Quinn's buffers");
        let error = receive.read_to_end(8192).await.unwrap_err();
        assert!(matches!(error, quinn::ReadToEndError::Read(quinn::ReadError::Reset(_))), "expired stream was not reset: {error}");
        Ok(())
    }

    #[tokio::test]
    async fn a_keyframe_body_is_released_after_the_viewer_acknowledges_it() -> anyhow::Result<()> {
        let gate = std::sync::Arc::new(tokio::sync::Semaphore::new(1));
        let payload = crate::quic::tests::test_keyframe_body(gate.clone(), vec![7; 4096]).await?;
        let (_server, _client, sender, viewer) = crate::quic::tests::keyframe_connection_pair(64).await?;
        let header = [0; MEDIA_HEADER_SIZE];
        let sending_connection = sender.clone();
        let sending = tokio::spawn(async move { send_keyframe(&sending_connection, &header, payload).await });
        let mut receive = tokio::time::timeout(Duration::from_secs(3), viewer.accept_uni()).await??;
        assert!(gate.clone().try_acquire_owned().is_err(), "the slow send must still own the read permit");
        let received = receive.read_to_end(8192).await?;
        assert_eq!(&received[MEDIA_HEADER_SIZE..], &[7; 4096]);
        assert!(tokio::time::timeout(Duration::from_secs(3), sending).await??);
        assert_eq!(gate.available_permits(), 1, "acknowledged data must release the shared body budget");
        Ok(())
    }

    #[test]
    fn wrong_channel_warning_is_logged_once_per_interval() {
        let throttle = WarnThrottle::default();
        let start = throttle.origin;
        let interval = WRONG_CHANNEL_LOG_INTERVAL;
        assert!(throttle.allow(start, interval), "the first drop is logged");
        assert!(!throttle.allow(start + Duration::from_secs(1), interval), "a flood is not logged again");
        assert!(!throttle.allow(start + Duration::from_millis(9_999), interval), "still inside the interval");
        assert!(throttle.allow(start + Duration::from_secs(10), interval), "logged again after the interval");
        assert!(!throttle.allow(start + Duration::from_secs(11), interval), "and throttled again");
    }

    #[test]
    fn each_session_has_its_own_throttle() {
        let first = WarnThrottle::default();
        let second = WarnThrottle::default();
        let now = first.origin + Duration::from_secs(1);
        assert!(first.allow(now, WRONG_CHANNEL_LOG_INTERVAL));
        assert!(second.allow(now, WRONG_CHANNEL_LOG_INTERVAL), "another session is logged on its own");
    }
}
