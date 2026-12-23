//! Session management, peer IDs allocation, and active voice room registry.

use std::collections::{HashSet, VecDeque};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};

use dashmap::DashMap;
use finch_protocol::activities::RingStatus;
use finch_protocol::messages::ServerMessage;
use tokio::sync::mpsc::Sender;
use uuid::Uuid;

use crate::config::LimitsConfig;
use crate::limits::MediaRateLimiter;

/// A connected client session.
#[derive(Clone)]
pub struct ClientSession {
    pub token_id: String,
    pub peer_id: u32,
    pub user_id: Uuid,
    /// The name shown to other users (display name, or the login when none is set).
    pub username: String,
    pub role: String,
    pub current_voice_channel: Option<u32>,
    pub muted: bool,
    pub deafened: bool,
    /// True while this peer is sharing its screen in its voice channel.
    pub sharing_screen: bool,
    pub screen_epoch: u8,
    /// Server-side identity for a started share, including shares whose wire epoch is zero.
    pub screen_generation: u64,
    /// Silenced by a moderator; cleared when the person leaves the room.
    pub server_muted: bool,
    /// Accepts `VoiceMoved` and `JoinSoundChanged` on the control stream.
    pub supports_voice_extensions: bool,
    pub client_level: u16,
    pub activity: Option<String>,
    pub last_activity_update: Option<std::time::Instant>,
    pub connection: quinn::Connection,
    pub control_tx: Sender<ServerMessage>,
    /// Media this participant may send per second; checked for every datagram it sends (see `sfu.rs`).
    pub media: Arc<Mutex<MediaRateLimiter>>,
    /// Throttles the wrong-channel warning for this session's datagrams (see `sfu.rs`).
    pub wrong_channel_warn: Arc<crate::sfu::WarnThrottle>,
}

/// A voice room tracking active participants.
#[derive(Default)]
pub struct VoiceRoom {
    pub music: crate::music::queue::RoomMusic,
    pub activities: crate::activities::RoomActivities,
    /// Peer IDs of users currently in this voice room.
    pub participants: HashSet<u32>,
    /// Streamers in this room and their active viewers (streamer_peer_id -> set of viewer_peer_ids).
    pub screen_subscribers: HashMapStreamers,
}

type HashMapStreamers = std::collections::HashMap<u32, HashSet<u32>>;

/// Registry managing active sessions and rooms.
#[derive(Clone)]
pub struct SessionManager {
    pub(crate) member_activity: Arc<crate::member_activity::MemberActivity>,
    /// Configured before the API/QUIC listeners begin accepting clients.
    pub music: Arc<std::sync::OnceLock<Arc<crate::music::MusicService>>>,
    /// Soundboard settings, set with the router; unset means the default (enabled).
    pub soundboard: Arc<std::sync::OnceLock<crate::config::SoundboardConfig>>,
    /// One active reporting device per user. Serializes updates, clears and snapshots.
    activities: Arc<std::sync::Mutex<std::collections::HashMap<Uuid, (u32, String)>>>,
    next_peer_id: Arc<AtomicU32>,
    /// Map session_peer_id -> ClientSession
    pub sessions: Arc<DashMap<u32, ClientSession>>,
    /// Map user UUID -> session_peer_id
    pub user_to_peer: Arc<DashMap<Uuid, u32>>,
    /// Map channel short_id -> VoiceRoom
    pub voice_rooms: Arc<DashMap<u32, VoiceRoom>>,
    /// Map channel UUID -> short_id
    pub channel_to_short: Arc<DashMap<Uuid, u32>>,
    /// Map channel short_id -> channel UUID
    pub short_to_channel: Arc<DashMap<u32, Uuid>>,
    /// When each user last had a typing hint forwarded (to throttle them).
    pub last_typing: Arc<DashMap<Uuid, std::time::Instant>>,
    /// Messages per person, to stop floods: `(limit, window)`.
    message_rule: Arc<std::sync::Mutex<(usize, std::time::Duration)>>,
    message_hits: Arc<crate::limits::WindowLimiter>,
    /// Other things a person could repeat endlessly (status changes).
    action_hits: Arc<crate::limits::WindowLimiter>,
    /// Recent keyframe requests per (viewer peer, streamer peer), kept for the last second.
    keyframe_hits: Arc<DashMap<(u32, u32), VecDeque<std::time::Instant>>>,
    /// Users whose mute/deafen broadcast is waiting for the window to free (one trailing broadcast each).
    voice_broadcast_pending: Arc<DashMap<u32, ()>>,
    /// Per-participant media limits, set with the router; unset means the defaults.
    media_config: Arc<std::sync::OnceLock<LimitsConfig>>,
    /// One media budget per user, shared by all of that user's sessions; dropped with the last session.
    media_budgets: Arc<DashMap<Uuid, Arc<Mutex<MediaRateLimiter>>>>,
    /// Calls that are ringing now.
    pub(crate) rings: Arc<Mutex<Vec<crate::ring::Ring>>>,
    /// Held while a room activity changes and is sent, so states arrive in order.
    pub(crate) doubles: Arc<std::sync::OnceLock<crate::api::double_ai::Provider>>,
    pub(crate) activity_order: Arc<tokio::sync::Mutex<()>>,
    /// Sign-in deadline and unauthenticated slots, set with the limits; unset means the defaults.
    preauth: Arc<std::sync::OnceLock<crate::limits::PreAuth>>,
}

impl Default for SessionManager {
    fn default() -> Self {
        Self::new()
    }
}

impl SessionManager {
    /// Keep optional control variants away from clients that cannot decode them.
    fn accepts_message(session: &ClientSession, msg: &ServerMessage) -> bool {
        session.client_level >= msg.minimum_client_level()
            && (!matches!(msg, ServerMessage::JoinSoundChanged { .. } | ServerMessage::VoiceMoved { .. })
                || session.supports_voice_extensions)
    }

    pub fn send_control_to_peer(&self, peer_id: u32, msg: &ServerMessage) {
        let targets = self.sessions.get(&peer_id)
            .filter(|session| Self::accepts_message(session, msg))
            .map(|session| vec![(peer_id, session.control_tx.clone(), session.connection.clone())])
            .unwrap_or_default();
        deliver(targets, msg);
    }
    pub fn new() -> Self {
        Self {
            member_activity: Arc::new(crate::member_activity::MemberActivity::default()),
            music: Arc::new(std::sync::OnceLock::new()),
            soundboard: Arc::new(std::sync::OnceLock::new()),
            activities: Arc::new(std::sync::Mutex::new(std::collections::HashMap::new())),
            next_peer_id: Arc::new(AtomicU32::new(1001)),
            sessions: Arc::new(DashMap::new()),
            user_to_peer: Arc::new(DashMap::new()),
            voice_rooms: Arc::new(DashMap::new()),
            channel_to_short: Arc::new(DashMap::new()),
            short_to_channel: Arc::new(DashMap::new()),
            last_typing: Arc::new(DashMap::new()),
            message_rule: Arc::new(std::sync::Mutex::new((30, std::time::Duration::from_secs(10)))),
            message_hits: Arc::new(crate::limits::WindowLimiter::default()),
            action_hits: Arc::new(crate::limits::WindowLimiter::default()),
            keyframe_hits: Arc::new(DashMap::new()),
            voice_broadcast_pending: Arc::new(DashMap::new()),
            media_config: Arc::new(std::sync::OnceLock::new()),
            media_budgets: Arc::new(DashMap::new()),
            rings: Arc::new(Mutex::new(Vec::new())),
            doubles: Default::default(),
            activity_order: Arc::new(tokio::sync::Mutex::new(())),
            preauth: Arc::new(std::sync::OnceLock::new()),
        }
    }

    /// Set the media limits and the pre-sign-in limits (before the listeners accept clients).
    /// `limits` must already be validated (the config loader does it once, with its warnings).
    pub fn set_media_limits(&self, limits: LimitsConfig) {
        self.preauth.set(crate::limits::PreAuth::from_limits(&limits)).ok();
        self.media_config.set(limits).ok();
    }

    /// The sign-in deadline and unauthenticated slot pool shared by all connections.
    pub fn preauth(&self) -> crate::limits::PreAuth {
        self.preauth
            .get_or_init(|| crate::limits::PreAuth::from_limits(&LimitsConfig::default()))
            .clone()
    }

    /// The media budget of `user_id`: shared by all of the user's sessions, created with the first one.
    pub fn media_budget(&self, user_id: Uuid) -> Arc<Mutex<MediaRateLimiter>> {
        self.media_budgets
            .entry(user_id)
            .or_insert_with(|| {
                let limits = self.media_config.get().cloned().unwrap_or_default();
                Arc::new(Mutex::new(MediaRateLimiter::new(&limits, std::time::Instant::now())))
            })
            .value()
            .clone()
    }

    /// Set how many messages one person may send per window.
    pub fn set_message_rule(&self, limit: usize, window: std::time::Duration) {
        if let Ok(mut rule) = self.message_rule.lock() {
            *rule = (limit.max(1), window);
        }
    }

    /// Count one `kind` of action of `user`: at most `max` per `window`; `Err(seconds)` when over.
    pub fn allow_action(&self, user: Uuid, kind: &str, max: usize, window: std::time::Duration) -> Result<(), u64> {
        self.action_hits.hit(&format!("{kind}:{user}"), std::time::Instant::now(), max, window)
    }

    /// True when `viewer_peer_id` is subscribed to the screen share of `streamer_peer_id`.
    pub fn is_screen_viewer(&self, viewer_peer_id: u32, streamer_peer_id: u32) -> bool {
        let short_id = self.sessions.get(&streamer_peer_id).and_then(|s| s.current_voice_channel);
        short_id.is_some_and(|short_id| {
            self.voice_rooms.get(&short_id).is_some_and(|room| {
                room.screen_subscribers
                    .get(&streamer_peer_id)
                    .is_some_and(|viewers| viewers.contains(&viewer_peer_id))
            })
        })
    }

    /// Keyframe requests from one viewer to one streamer: at most two per second. A request over
    /// the limit is dropped (`false`); a request after the window has passed goes through.
    pub fn allow_keyframe_request(&self, viewer_peer_id: u32, streamer_peer_id: u32) -> bool {
        const MAX_PER_WINDOW: usize = 2;
        const WINDOW: std::time::Duration = std::time::Duration::from_secs(1);
        // Pairs that went quiet are swept once the table grows; a small table is left alone.
        const SWEEP_AT: usize = 256;

        let now = std::time::Instant::now();
        let mut queue = self.keyframe_hits.entry((viewer_peer_id, streamer_peer_id)).or_default();
        while queue.front().is_some_and(|first| now.duration_since(*first) >= WINDOW) {
            queue.pop_front();
        }
        if queue.len() >= MAX_PER_WINDOW {
            return false;
        }
        queue.push_back(now);
        drop(queue);
        if self.keyframe_hits.len() > SWEEP_AT {
            self.keyframe_hits.retain(|_, hits| hits.back().is_some_and(|last| now.duration_since(*last) < WINDOW));
        }
        true
    }

    /// Forget the keyframe request counts that involve `peer_id` (it left the room or disconnected).
    pub fn forget_keyframe_pairs(&self, peer_id: u32) {
        self.keyframe_hits.retain(|(viewer, streamer), _| *viewer != peer_id && *streamer != peer_id);
    }

    /// Mark `peer` as having a trailing voice-state broadcast scheduled. `false` when one already is.
    pub fn mark_voice_broadcast_pending(&self, peer: u32) -> bool {
        self.voice_broadcast_pending.insert(peer, ()).is_none()
    }

    /// The trailing voice-state broadcast of `peer` has run (or is no longer needed).
    pub fn clear_voice_broadcast_pending(&self, peer: u32) {
        self.voice_broadcast_pending.remove(&peer);
    }

    /// Count a message of `user`; `Err(seconds)` when they are sending too fast.
    pub fn allow_message(&self, user: Uuid) -> Result<(), u64> {
        let (limit, window) = self.message_rule.lock().map(|rule| *rule).unwrap_or((30, std::time::Duration::from_secs(10)));
        self.message_hits.hit(&user.to_string(), std::time::Instant::now(), limit, window)
    }

    /// Allocate a new monotonic session peer ID.
    pub fn allocate_peer_id(&self) -> u32 {
        self.next_peer_id.fetch_add(1, Ordering::Relaxed)
    }

    /// Register a channel mapping.
    pub fn register_channel(&self, channel_id: Uuid, short_id: u32) {
        self.channel_to_short.insert(channel_id, short_id);
        self.short_to_channel.insert(short_id, channel_id);
        self.voice_rooms.entry(short_id).or_default();
    }

    /// Register an authenticated user session.
    pub fn register_session(&self, session: ClientSession) {
        self.member_activity.connected(session.peer_id, session.user_id, session.current_voice_channel);
        self.user_to_peer.insert(session.user_id, session.peer_id);
        self.sessions.insert(session.peer_id, session);
    }

    /// Unregister a session upon disconnection.
    pub fn unregister_session(&self, peer_id: u32) {
        let mut activities = self.activities.lock().unwrap_or_else(|error| error.into_inner());
        if let Some((_, session)) = self.sessions.remove(&peer_id) {
            self.member_activity.disconnected(peer_id);
            if activities.get(&session.user_id).is_some_and(|(owner, _)| *owner == peer_id) {
                activities.remove(&session.user_id);
                self.broadcast_control(&ServerMessage::ActivityChanged { user_id: session.user_id, game: None });
            }
            if let dashmap::mapref::entry::Entry::Occupied(mut entry) = self.user_to_peer.entry(session.user_id)
                && *entry.get() == peer_id
            {
                let remaining = self.sessions.iter()
                    .filter(|active| active.user_id == session.user_id)
                    .map(|active| active.peer_id)
                    .max();
                if let Some(remaining) = remaining {
                    entry.insert(remaining);
                } else {
                    entry.remove();
                }
            }
            self.forget_keyframe_pairs(peer_id);
            // The media budget is the user's: it goes when the user's last session does.
            if !self.sessions.iter().any(|active| active.user_id == session.user_id) {
                self.media_budgets.remove(&session.user_id);
                self.finish_rings(RingStatus::Offline, |ring| ring.callee == session.user_id);
            }
            if let Some(short_id) = session.current_voice_channel {
                self.leave_voice(peer_id, short_id);
            }
        }
    }

    pub fn activities(&self) -> Vec<finch_protocol::models::UserActivity> {
        self.activities.lock().unwrap_or_else(|error| error.into_inner()).iter()
            .map(|(&user_id, (_, game))| finch_protocol::models::UserActivity { user_id, game: game.clone() })
            .collect()
    }

    pub fn set_game_tracking(&self, peer_id: u32, enabled: bool) {
        let activities = self.activities.lock().unwrap_or_else(|error| error.into_inner());
        if let Some(session) = self.sessions.get(&peer_id) {
            self.member_activity.tracking(peer_id, session.user_id, enabled, activities.get(&session.user_id));
        }
    }

    /// Clears always bypass the nonempty update cooldown so privacy changes take effect at once.
    pub fn set_activity(&self, peer_id: u32, game: Option<&str>, now: std::time::Instant) {
        let game = game.map(|title| title.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(64).collect::<String>())
            .filter(|title| !title.is_empty());
        let mut activities = self.activities.lock().unwrap_or_else(|error| error.into_inner());
        let Some(mut session) = self.sessions.get_mut(&peer_id) else { return; };
        if game.is_some() {
            if session.last_activity_update.is_some_and(|last| now.saturating_duration_since(last) < std::time::Duration::from_secs(5)) {
                return;
            }
            session.last_activity_update = Some(now);
        }
        session.activity = game.clone();
        let user_id = session.user_id;
        drop(session);
        let previous = activities.get(&user_id).map(|(_, game)| game.clone());
        match &game {
            Some(game) => { activities.insert(user_id, (peer_id, game.clone())); }
            None if activities.get(&user_id).is_some_and(|(owner, _)| *owner == peer_id) => { activities.remove(&user_id); }
            None => return,
        }
        self.member_activity.game_changed(user_id, activities.get(&user_id));
        if previous != game {
            self.broadcast_control(&ServerMessage::ActivityChanged { user_id, game });
        }
    }

    /// Remove peer from voice room state without touching sessions map.
    fn remove_peer_from_voice_room(&self, peer_id: u32, short_id: u32) {
        let removed = if let Some(mut room) = self.voice_rooms.get_mut(&short_id) {
            room.participants.remove(&peer_id);
            room.screen_subscribers.remove(&peer_id);
            for viewers in room.screen_subscribers.values_mut() {
                viewers.remove(&peer_id);
            }
            if room.participants.is_empty() {
                room.activities.clear();
                room.music.clear()
            } else { Vec::new() }
        } else { Vec::new() };
        // The call led to the room its caller has now left.
        self.finish_rings(RingStatus::Cancelled, |ring| ring.caller_peer == peer_id && ring.room == short_id);
        self.forget_keyframe_pairs(peer_id);
        if let Some(music) = self.music.get() { music.dispose_tracks(removed); }
    }

    /// Join a voice room by short_id.
    pub fn join_voice(&self, peer_id: u32, short_id: u32) {
        let old_short = if let Some(mut session) = self.sessions.get_mut(&peer_id) {
            let old = session.current_voice_channel;
            session.current_voice_channel = Some(short_id);
            self.member_activity.voice_changed(peer_id, Some(short_id));
            old
        } else {
            None
        };

        if let Some(old) = old_short.filter(|old| *old != short_id) {
            self.remove_peer_from_voice_room(peer_id, old);
        }

        let mut room = self.voice_rooms.entry(short_id).or_default();
        room.participants.insert(peer_id);
        drop(room);
        // Coming to the caller's room answers the call, whichever way they came.
        if let Some(user_id) = self.sessions.get(&peer_id).map(|session| session.user_id) {
            self.finish_rings(RingStatus::Accepted, |ring| ring.callee == user_id && ring.room == short_id);
        }
    }

    /// Start a new share and return its voice room.
    pub fn start_screen_share(&self, peer_id: u32, epoch: u8) -> Option<u32> {
        let mut session = self.sessions.get_mut(&peer_id)?;
        let channel = session.current_voice_channel?;
        session.screen_epoch = epoch & finch_protocol::media::SCREEN_EPOCH_MASK;
        session.screen_generation = session.screen_generation.wrapping_add(1);
        session.sharing_screen = true;
        Some(channel)
    }

    /// Mark whether `peer_id` is sharing its screen. Returns the previous value.
    pub fn set_sharing(&self, peer_id: u32, sharing: bool) -> bool {
        self.sessions
            .get_mut(&peer_id)
            .map(|mut session| std::mem::replace(&mut session.sharing_screen, sharing))
            .unwrap_or(false)
    }

    /// Leave a voice room.
    pub fn leave_voice(&self, peer_id: u32, short_id: u32) {
        if let Some(mut session) = self.sessions.get_mut(&peer_id)
            && session.current_voice_channel == Some(short_id)
        {
            session.current_voice_channel = None;
            session.server_muted = false;
            self.member_activity.voice_changed(peer_id, None);
        }

        self.remove_peer_from_voice_room(peer_id, short_id);
    }

    /// Take everyone out of the voice room of `short_id` and forget the room.
    /// Returns who was in it: `(peer_id, user_id, was_sharing_screen)`.
    pub fn close_voice_room(&self, short_id: u32) -> Vec<(u32, Uuid, bool)> {
        let participants: Vec<u32> = self
            .voice_rooms
            .get(&short_id)
            .map(|room| room.participants.iter().copied().collect())
            .unwrap_or_default();
        let mut evicted = Vec::new();
        for peer_id in participants {
            let info = self.sessions.get_mut(&peer_id).map(|mut session| {
                session.current_voice_channel = None;
                self.member_activity.voice_changed(peer_id, None);
                (session.user_id, std::mem::replace(&mut session.sharing_screen, false))
            });
            if let Some((user_id, was_sharing)) = info {
                evicted.push((peer_id, user_id, was_sharing));
            }
        }
        for (peer_id, _, _) in &evicted {
            self.forget_keyframe_pairs(*peer_id);
        }
        self.finish_rings(RingStatus::Cancelled, |ring| ring.room == short_id);
        if let Some((_, mut room)) = self.voice_rooms.remove(&short_id)
            && let Some(music) = self.music.get()
        { music.dispose_tracks(room.music.clear()); }
        if let Some((_, channel_id)) = self.short_to_channel.remove(&short_id) {
            self.channel_to_short.remove(&channel_id);
        }
        evicted
    }

    /// Validate the selected device and return its current share epoch. Media can go out over
    /// separate QUIC paths, so install the subscription only after the viewer confirms readiness.
    pub fn screen_subscription(&self, viewer: u32, user: Uuid, peer: u32, ready_epoch: Option<u8>) -> Option<u8> {
        if viewer == peer { return None; }
        let channel = self.sessions.get(&viewer).and_then(|s| s.current_voice_channel)?;
        // Same lock order as broadcast_voice.
        let mut room = self.voice_rooms.get_mut(&channel)?;
        let streamer = self.sessions.get(&peer)?;
        if streamer.user_id != user || !streamer.sharing_screen || streamer.current_voice_channel != Some(channel)
            || !room.participants.contains(&viewer) || !room.participants.contains(&peer)
        {
            return None;
        }
        let epoch = streamer.screen_epoch;
        if let Some(ready_epoch) = ready_epoch {
            if ready_epoch != epoch { return None; }
            room.screen_subscribers.entry(peer).or_default().insert(viewer);
        }
        Some(epoch)
    }

    pub fn clear_screen_subscriptions(&self, room_id: u32, streamer_peer_id: u32) {
        if let Some(mut room) = self.voice_rooms.get_mut(&room_id) {
            room.screen_subscribers.remove(&streamer_peer_id);
        }
    }

    /// Subscribe a viewer to a streamer's screen; only members of the same voice room may watch.
    pub fn subscribe_screen(&self, viewer_peer_id: u32, streamer_peer_id: u32) {
        let short_id = self.sessions.get(&streamer_peer_id).and_then(|s| s.current_voice_channel);
        let viewer_room = self.sessions.get(&viewer_peer_id).and_then(|s| s.current_voice_channel);
        if short_id.is_none() || viewer_room != short_id {
            tracing::warn!(
                "Peer {viewer_peer_id} tried to watch peer {streamer_peer_id} outside their voice room"
            );
            return;
        }
        if let Some(short_id) = short_id
            && let Some(mut room) = self.voice_rooms.get_mut(&short_id)
        {
            room.screen_subscribers
                .entry(streamer_peer_id)
                .or_default()
                .insert(viewer_peer_id);
        }
    }

    /// Unsubscribe viewer from streamer's screen share.
    pub fn unsubscribe_screen(&self, viewer_peer_id: u32, streamer_peer_id: u32) {
        let short_id = self.sessions.get(&streamer_peer_id).and_then(|s| s.current_voice_channel);
        if let Some(short_id) = short_id
            && let Some(mut room) = self.voice_rooms.get_mut(&short_id)
            && let Some(viewers) = room.screen_subscribers.get_mut(&streamer_peer_id)
        {
            viewers.remove(&viewer_peer_id);
        }
    }

    /// Broadcast a Control Stream message to all connected sessions.
    pub async fn broadcast_all(&self, msg: ServerMessage) {
        self.broadcast_control(&msg);
    }

    fn broadcast_control(&self, msg: &ServerMessage) {
        let targets: Vec<_> = self
            .sessions
            .iter()
            .filter(|session| Self::accepts_message(session, msg))
            .map(|entry| (*entry.key(), entry.value().control_tx.clone(), entry.value().connection.clone()))
            .collect();
        deliver(targets, msg);
    }

    /// Broadcast to everybody except the sessions of `user_id`.
    pub async fn broadcast_except_user(&self, msg: ServerMessage, user_id: Uuid) {
        let targets: Vec<_> = self
            .sessions
            .iter()
            .filter(|entry| entry.value().user_id != user_id)
            .filter(|session| Self::accepts_message(session, &msg))
            .map(|entry| (*entry.key(), entry.value().control_tx.clone(), entry.value().connection.clone()))
            .collect();
        deliver(targets, &msg);
    }

    pub async fn broadcast_voice(&self, short_id: u32, msg: ServerMessage, exclude_peer_id: Option<u32>) {
        let targets: Vec<_> = if let Some(room) = self.voice_rooms.get(&short_id) {
            room.participants
                .iter()
                .filter(|&&peer_id| Some(peer_id) != exclude_peer_id)
                .filter_map(|&peer_id| {
                    self.sessions
                        .get(&peer_id)
                        .filter(|session| Self::accepts_message(session, &msg))
                        .map(|s| (peer_id, s.control_tx.clone(), s.connection.clone()))
                })
                .collect()
        } else {
            Vec::new()
        };
        deliver(targets, &msg);
    }
}

/// Queue `msg` for every target without waiting. A client whose control queue is full is not
/// keeping up; it is disconnected instead of stalling delivery to everyone else.
fn deliver(targets: Vec<(u32, Sender<ServerMessage>, quinn::Connection)>, msg: &ServerMessage) {
    for (peer_id, tx, connection) in targets {
        if let Err(tokio::sync::mpsc::error::TrySendError::Full(_)) = tx.try_send(msg.clone()) {
            tracing::warn!("Control queue of peer {peer_id} is full; disconnecting the slow client");
            connection.close(0u32.into(), b"control queue overflow");
        }
    }
}

#[cfg(test)]
mod keyframe_pair_tests {
    use super::*;

    fn manager() -> SessionManager {
        SessionManager::new()
    }

    /// A request time that is long past the one-second window.
    fn stale() -> std::time::Instant {
        std::time::Instant::now() - std::time::Duration::from_secs(5)
    }

    #[test]
    fn forgetting_a_peer_drops_every_pair_it_is_in() {
        let sessions = manager();
        sessions.keyframe_hits.insert((1, 2), VecDeque::from([stale()]));
        sessions.keyframe_hits.insert((3, 1), VecDeque::from([stale()]));
        sessions.keyframe_hits.insert((4, 5), VecDeque::from([stale()]));

        sessions.forget_keyframe_pairs(1);

        assert_eq!(sessions.keyframe_hits.len(), 1);
        assert!(sessions.keyframe_hits.contains_key(&(4, 5)));
    }

    #[test]
    fn stale_pairs_are_swept_once_the_table_grows_past_256() {
        let sessions = manager();
        for i in 0..300u32 {
            sessions.keyframe_hits.insert((i, 9_999), VecDeque::from([stale()]));
        }

        // A fresh request from a new pair takes the sweep path (table is over 256 entries).
        assert!(sessions.allow_keyframe_request(1, 2));

        assert_eq!(sessions.keyframe_hits.len(), 1, "only the fresh pair should be left");
        assert!(sessions.keyframe_hits.contains_key(&(1, 2)));
    }

    #[test]
    fn a_small_table_keeps_stale_pairs_until_it_grows() {
        let sessions = manager();
        sessions.keyframe_hits.insert((7, 8), VecDeque::from([stale()]));

        assert!(sessions.allow_keyframe_request(1, 2));

        assert!(sessions.keyframe_hits.contains_key(&(7, 8)));
    }

    #[test]
    fn pending_voice_broadcast_is_marked_once_until_cleared() {
        let sessions = manager();
        let peer = 1001;

        assert!(sessions.mark_voice_broadcast_pending(peer));
        assert!(!sessions.mark_voice_broadcast_pending(peer));
        sessions.clear_voice_broadcast_pending(peer);
        assert!(sessions.mark_voice_broadcast_pending(peer));
    }

    #[test]
    fn pending_voice_broadcast_is_per_session_not_per_user() {
        // Two sessions of one person: the old session's pending flag must not block the new one.
        let sessions = manager();

        assert!(sessions.mark_voice_broadcast_pending(1001));
        assert!(sessions.mark_voice_broadcast_pending(1002));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn negotiated_control_variants_are_filtered_on_every_delivery_path() {
        let (server, client, connection, remote) = connection_pair().await;
        let manager = SessionManager::new();
        let room = 5;
        manager.register_channel(Uuid::new_v4(), room);
        let mut receivers = Vec::new();
        for (peer_id, client_level) in [(1001, 0), (1002, 149), (1003, 150)] {
            let (control_tx, control_rx) = tokio::sync::mpsc::channel(8);
            let user_id = Uuid::new_v4();
            manager.register_session(ClientSession {
                token_id: String::new(), peer_id, user_id,
                username: "client".into(), role: "member".into(), current_voice_channel: None,
                muted: false, deafened: false, sharing_screen: false, screen_epoch: 0, screen_generation: 0, server_muted: false,
                supports_voice_extensions: true, client_level, activity: None, last_activity_update: None,
                connection: connection.clone(), control_tx, media: manager.media_budget(user_id),
                wrong_channel_warn: Default::default(),
            });
            manager.join_voice(peer_id, room);
            receivers.push((client_level, control_rx));
        }
        let message = ServerMessage::ActivityChanged { user_id: Uuid::new_v4(), game: Some("Game".into()) };
        manager.broadcast_all(message.clone()).await;
        manager.broadcast_except_user(message.clone(), Uuid::new_v4()).await;
        manager.broadcast_voice(room, message.clone(), None).await;
        for peer in [1001, 1002, 1003] { manager.send_control_to_peer(peer, &message); }
        for (level, mut receiver) in receivers {
            if level >= 150 {
                for _ in 0..4 { assert_eq!(receiver.try_recv().unwrap(), message); }
            }
            assert!(receiver.try_recv().is_err(), "unsupported control variant reached level {level}");
        }
        drop((server, client, remote));
    }

    async fn connection_pair() -> (quinn::Endpoint, quinn::Endpoint, quinn::Connection, quinn::Connection) {
        let (cert, key) = crate::quic::generate_self_signed_cert().unwrap();
        let config = crate::quic::make_server_config_with(cert.clone(), key).unwrap();
        let server = quinn::Endpoint::server(config, "127.0.0.1:0".parse().unwrap()).unwrap();
        let mut roots = rustls::RootCertStore::empty();
        roots.add(cert).unwrap();
        let mut tls = rustls::ClientConfig::builder().with_root_certificates(roots).with_no_client_auth();
        tls.alpn_protocols = vec![b"finchspeak/0.1".to_vec()];
        let crypto = quinn::crypto::rustls::QuicClientConfig::try_from(tls).unwrap();
        let mut client = quinn::Endpoint::client("127.0.0.1:0".parse().unwrap()).unwrap();
        client.set_default_client_config(quinn::ClientConfig::new(Arc::new(crypto)));
        let outgoing = client.connect(server.local_addr().unwrap(), "localhost").unwrap();
        let incoming = async { server.accept().await.unwrap().await.unwrap() };
        let (client_conn, server_conn) = tokio::time::timeout(std::time::Duration::from_secs(5), async {
            tokio::join!(outgoing, incoming)
        }).await.expect("local QUIC handshake timed out");
        (server, client, server_conn, client_conn.unwrap())
    }

    async fn registered_twice() -> (SessionManager, Uuid, quinn::Endpoint, quinn::Endpoint, quinn::Connection) {
        let (server, client, connection, remote) = connection_pair().await;
        let manager = SessionManager::new();
        let user_id = Uuid::new_v4();
        for peer_id in [1001, 1002] {
            let (control_tx, _) = tokio::sync::mpsc::channel(8);
            manager.register_session(ClientSession {
                token_id: String::new(),
                peer_id, user_id, username: "alice".into(), role: "member".into(),
                current_voice_channel: None, muted: false, deafened: false, sharing_screen: false, screen_epoch: 0, screen_generation: 0, server_muted: false,
                supports_voice_extensions: false, client_level: 0, activity: None, last_activity_update: None,
                connection: connection.clone(), control_tx, media: manager.media_budget(user_id),
                wrong_channel_warn: Default::default(),
            });
        }
        (manager, user_id, server, client, remote)
    }

    #[tokio::test]
    async fn aud030_older_disconnect_preserves_newer_mapping() {
        let (manager, user, _server, _client, _remote) = registered_twice().await;
        manager.unregister_session(1001);
        assert_eq!(manager.user_to_peer.get(&user).map(|peer| *peer), Some(1002));
    }

    #[tokio::test]
    async fn two_sessions_of_one_user_share_one_media_budget() {
        let (manager, user, _server, _client, _remote) = registered_twice().await;
        let first = manager.media_budget(user);
        assert!(Arc::ptr_eq(&first, &manager.media_budget(user)), "a second session reuses the budget");
        assert!(!Arc::ptr_eq(&first, &manager.media_budget(Uuid::new_v4())), "other users have their own");
    }

    #[tokio::test]
    async fn the_media_budget_is_released_with_the_last_session_of_the_user() {
        let (manager, user, _server, _client, _remote) = registered_twice().await;
        let before = manager.media_budget(user);
        manager.unregister_session(1001);
        assert!(Arc::ptr_eq(&before, &manager.media_budget(user)), "one session is still open");
        manager.unregister_session(1002);
        assert!(!Arc::ptr_eq(&before, &manager.media_budget(user)), "the last session released it");
    }

    #[tokio::test]
    async fn activity_cooldown_is_per_session_and_clear_does_not_reopen_it() {
        let (manager, user, _server, _client, _remote) = registered_twice().await;
        let now = std::time::Instant::now();
        manager.set_activity(1001, Some("Portal"), now);
        assert_eq!(manager.activities()[0].game, "Portal");
        manager.set_activity(1001, Some("Hades"), now + std::time::Duration::from_secs(4));
        assert_eq!(manager.activities()[0].game, "Portal");
        manager.set_activity(1001, None, now + std::time::Duration::from_secs(4));
        assert!(manager.activities().is_empty());
        manager.set_activity(1001, Some("Hades"), now + std::time::Duration::from_secs(4));
        assert!(manager.activities().is_empty());
        manager.set_activity(1001, Some("Hades"), now + std::time::Duration::from_secs(5));
        assert_eq!(manager.activities()[0].game, "Hades");
        manager.set_activity(1002, Some("Other device"), now);
        assert_eq!(manager.activities()[0].game, "Other device");
        manager.unregister_session(1001);
        assert_eq!(manager.activities()[0].game, "Other device");
        manager.unregister_session(1002);
        assert!(!manager.activities().iter().any(|activity| activity.user_id == user));
    }

    #[tokio::test]
    async fn aud030_newer_disconnect_restores_remaining_session() {
        let (manager, user, _server, _client, _remote) = registered_twice().await;
        manager.unregister_session(1002);
        assert_eq!(manager.user_to_peer.get(&user).map(|peer| *peer), Some(1001));
        manager.unregister_session(1001);
        assert!(!manager.user_to_peer.contains_key(&user));
    }

    #[test]
    fn test_peer_id_allocation() {
        let manager = SessionManager::new();
        assert_eq!(manager.allocate_peer_id(), 1001);
        assert_eq!(manager.allocate_peer_id(), 1002);
    }

    #[test]
    fn test_channel_mapping() {
        let manager = SessionManager::new();
        let uuid = Uuid::new_v4();
        manager.register_channel(uuid, 5);

        assert_eq!(manager.channel_to_short.get(&uuid).map(|v| *v), Some(5));
        assert_eq!(manager.short_to_channel.get(&5).map(|v| *v), Some(uuid));
    }
}
