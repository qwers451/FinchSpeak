//! Client ↔ Server message types for the QUIC Control Stream.
//!
//! Messages are serialized with MessagePack and framed as:
//! `[4 bytes big-endian length][N bytes MessagePack payload]`

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::activities::{ActivityCommand, RingStatus, RoomActivityState};
use crate::models::{
    AttachmentInfo, Channel, ChannelMapping, HistoryMessage, MusicRoomState, ReplyRef, ServerState, ShareEndReason, UserStatus, VideoCodec,
};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum MusicCommand {
    Enqueue { track_id: Uuid },
    Pause,
    Resume,
    Skip,
    Seek { position_ms: u64 },
    Remove { entry_id: Uuid },
    Clear,
}

// ─── Client → Server ────────────────────────────────────────────────────────

/// Messages sent from the client to the server on the Control Stream.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "type")]
pub enum ClientMessage {
    MusicCommand { command: MusicCommand },
    /// First message after QUIC handshake — authenticate with a JWT token.
    Authenticate {
        token: String,
        /// Understands the `VoiceMoved` and `JoinSoundChanged` server messages.
        #[serde(default)]
        supports_voice_extensions: bool,
        /// Highest control protocol level understood by this client.
        #[serde(default)]
        client_level: u16,
    },

    /// Join a voice channel. The client can only be in one voice channel at a time.
    JoinVoice {
        channel_id: Uuid,
    },

    /// Leave the current voice channel.
    LeaveVoice,

    /// The user is typing in a channel (for the "is typing" hint; clients send it at most every few seconds).
    Typing {
        channel_id: Uuid,
    },

    /// Call everybody in my voice room to `target_channel` (the caller flies there with a separate JoinVoice).
    CallFlock {
        target_channel: Uuid,
    },

    /// Call one person (online, not in my room) to my voice room.
    CallUser {
        user_id: Uuid,
    },

    /// Ring one person: they hear `ringtone` (a built-in melody or `sound:<soundboard id>`) until they answer.
    RingUser {
        user_id: Uuid,
        #[serde(default)]
        ringtone: String,
    },

    /// Hang up a call I started.
    CancelRing {
        ring_id: Uuid,
    },

    /// Answer or decline a call to me. Joining the caller's room also answers it.
    AnswerRing {
        ring_id: Uuid,
        accept: bool,
    },

    /// Start, play or close the activity of my voice room.
    RoomActivityCommand {
        command: ActivityCommand,
    },

    /// Play a soundboard sound for everybody in my voice room (each client plays it from its own cache).
    PlaySound {
        sound_id: Uuid,
    },

    /// Choose how you appear while connected (not `Offline`), with an optional short text.
    SetStatus {
        status: UserStatus,
        #[serde(default)]
        text: Option<String>,
    },

    /// Share only a short game title, or clear this device's report.
    SetActivity { game: Option<String> },

    /// Update own voice state (mute/deafen).
    UpdateVoiceState {
        muted: bool,
        deafened: bool,
    },

    /// Send a text message to a channel.
    SendMessage {
        channel_id: Uuid,
        content: String,
        /// IDs of previously uploaded attachments to include.
        #[serde(default)]
        attachments: Vec<Uuid>,
        /// Chosen by the sender. Echoed in [`ServerMessage::NewMessage`] and
        /// [`ServerMessage::MessageRejected`], and makes a retry idempotent: a message with an
        /// id the sender already used is not stored or broadcast again.
        #[serde(default)]
        client_msg_id: Option<Uuid>,
        /// The message this one answers (same channel).
        #[serde(default)]
        reply_to: Option<Uuid>,
    },

    /// Request chat message history for a channel.
    FetchHistory {
        channel_id: Uuid,
        /// Fetch messages created before this unix timestamp (None = latest).
        before: Option<i64>,
        /// Maximum number of messages to return.
        limit: u32,
    },

    /// Start screen sharing in the current voice channel.
    StartScreenShare {
        #[serde(default)]
        epoch: u8,
        codec: VideoCodec,
        width: u32,
        height: u32,
        fps: u8,
    },

    /// Stop screen sharing.
    StopScreenShare,

    /// Subscribe to a user's screen share stream.
    SubscribeScreenShare {
        target_user_id: Uuid,
    },

    /// Unsubscribe from a user's screen share stream.
    UnsubscribeScreenShare {
        target_user_id: Uuid,
    },

    /// Request an IDR keyframe from a streamer when delta frames are lost.
    RequestKeyframe {
        #[serde(default)]
        loss: bool,
        target_peer_id: u32,
    },

    /// Heartbeat ping. Server responds with [`ServerMessage::Pong`].
    Ping {
        timestamp: u64,
    },

    /// Only after negotiation of the screen-peer feature.
    SubscribeScreenPeer { target_user_id: Uuid, target_peer_id: u32, attempt_id: u64 },
    UnsubscribeScreenPeer { target_peer_id: u32 },
    ConfirmScreenSubscription { target_user_id: Uuid, target_peer_id: u32, attempt_id: u64, epoch: u8 },
    /// Session-only consent on servers advertising game_stats.
    SetGameTracking { enabled: bool },
}

// ─── Server → Client ────────────────────────────────────────────────────────

/// Messages sent from the server to the client on the Control Stream.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "type")]
pub enum ServerMessage {
    MusicState { channel_id: Uuid, state: MusicRoomState, server_ms: u64 },
    /// Authentication succeeded. Contains session peer ID, channel mappings, and initial server state.
    Authenticated {
        user_id: Uuid,
        session_peer_id: u32,
        channels: Vec<ChannelMapping>,
        initial_state: ServerState,
    },

    /// An error occurred.
    Error {
        code: u16,
        message: String,
    },

    /// A new text message was posted in a channel (broadcast to all clients).
    NewMessage {
        message_id: Uuid,
        channel_id: Uuid,
        author_id: Uuid,
        author_name: String,
        content: String,
        #[serde(default)]
        attachments: Vec<AttachmentInfo>,
        timestamp: i64,
        /// The id the author gave this message, if any.
        #[serde(default)]
        client_msg_id: Option<Uuid>,
        #[serde(default)]
        reply_to: Option<ReplyRef>,
        /// Users the text mentions with `@login`, so clients can notify without opening the channel.
        #[serde(default)]
        mentions: Vec<Uuid>,
    },

    /// A [`ClientMessage::SendMessage`] that carried a `client_msg_id` was refused. Without an
    /// id the sender gets a plain [`ServerMessage::Error`].
    MessageRejected {
        client_msg_id: Uuid,
        code: u16,
        message: String,
    },

    /// Response to [`ClientMessage::FetchHistory`].
    MessageHistory {
        channel_id: Uuid,
        messages: Vec<HistoryMessage>,
        has_more: bool,
    },

    /// A user joined a voice channel.
    UserJoinedVoice {
        user_id: Uuid,
        peer_id: u32,
        username: String,
        channel_id: Uuid,
    },

    /// A user left a voice channel.
    UserLeftVoice {
        user_id: Uuid,
        peer_id: u32,
        channel_id: Uuid,
    },

    /// Voice state update for a user (mute/deafen changed).
    UserVoiceStateChanged {
        peer_id: u32,
        muted: bool,
        deafened: bool,
    },

    /// A moderator silenced (or un-silenced) someone in their voice room.
    ServerMuteChanged {
        peer_id: u32,
        server_muted: bool,
    },

    /// You were sent out of the voice room by a moderator.
    VoiceKicked {
        channel_id: Uuid,
    },

    /// A moderator moved you to another voice room; the client switches rooms itself.
    VoiceMoved {
        channel_id: Uuid,
    },

    /// A user started sharing their screen.
    ScreenShareStarted {
        user_id: Uuid,
        peer_id: u32,
        codec: VideoCodec,
        width: u32,
        height: u32,
        fps: u8,
    },

    /// A user stopped sharing their screen.
    ScreenShareStopped {
        peer_id: u32,
        /// Why it ended; servers that do not say mean "stopped".
        #[serde(default)]
        reason: ShareEndReason,
    },

    /// Instruct the streamer to immediately generate and send an IDR keyframe.
    KeyframeRequested,

    /// A channel was created (broadcast to all clients).
    ChannelCreated {
        channel: Channel,
    },

    /// A user changed their display name.
    UserProfileChanged {
        user_id: Uuid,
        display_name: String,
    },

    /// Someone calls you to a voice room; the client decides whether to fly there.
    FlockCall {
        from_user_id: Uuid,
        from_name: String,
        channel_id: Uuid,
    },

    /// Someone is ringing you; the matching [`ServerMessage::RingChanged`] ends it.
    IncomingRing {
        ring_id: Uuid,
        from_user_id: Uuid,
        from_name: String,
        channel_id: Uuid,
        ringtone: String,
    },

    /// A call changed state. Sent to the caller and, for the final states, to the person called.
    RingChanged {
        ring_id: Uuid,
        /// The person called.
        user_id: Uuid,
        status: RingStatus,
    },

    /// The activity of the voice room I am in (`None`: there is none).
    RoomActivityChanged {
        channel_id: Uuid,
        state: Option<RoomActivityState>,
        server_ms: u64,
    },

    /// A soundboard sound was played in a voice room (sent to everybody in it, the player included).
    SoundPlayed {
        sound_id: Uuid,
        user_id: Uuid,
    },

    /// Somebody is typing in a channel.
    UserTyping {
        channel_id: Uuid,
        user_id: Uuid,
        username: String,
    },

    /// A message was edited by its author.
    MessageEdited {
        message_id: Uuid,
        channel_id: Uuid,
        content: String,
        edited_at: i64,
    },

    /// Somebody added or removed an emoji reaction.
    ReactionChanged {
        message_id: Uuid,
        channel_id: Uuid,
        user_id: Uuid,
        emoji: String,
        added: bool,
    },

    /// A message was deleted (by its author or an admin).
    MessageDeleted {
        message_id: Uuid,
        channel_id: Uuid,
    },

    /// A channel was renamed, got a new topic or position.
    ChannelUpdated {
        channel: Channel,
    },

    /// A channel was deleted; people in it have already been sent out.
    ChannelDeleted {
        channel_id: Uuid,
    },

    /// A user's online presence changed.
    PresenceUpdate {
        user_id: Uuid,
        status: UserStatus,
        #[serde(default)]
        status_text: Option<String>,
    },

    /// Someone's profile picture changed (`None`: they removed it). The address changes with the picture.
    AvatarChanged {
        user_id: Uuid,
        avatar_url: Option<String>,
    },

    /// Someone set or removed their custom join sound; fetch it again (or fall back to the default tone).
    JoinSoundChanged {
        user_id: Uuid,
    },

    /// The most recently reporting device's game activity.
    ActivityChanged {
        user_id: Uuid,
        game: Option<String>,
    },

    /// Heartbeat pong — echo of the client's timestamp.
    Pong {
        timestamp: u64,
    },
    ScreenLoss,
    RoleChanged { user_id: Uuid, role: String },
    ScreenSubscriptionResult { attempt_id: u64, target_peer_id: u32, epoch: Option<u8> },
    ScreenSubscriptionConfirmed { attempt_id: u64, target_peer_id: u32, accepted: bool },
}

impl ServerMessage {
    /// Control variants introduced after legacy clients must be filtered before delivery.
    pub fn minimum_client_level(&self) -> u16 {
        match self {
            Self::ScreenLoss
            | Self::RoleChanged { .. }
            | Self::ScreenSubscriptionResult { .. }
            | Self::ScreenSubscriptionConfirmed { .. } => crate::CLIENT_LEVEL_1_8_3,
            Self::ActivityChanged { .. } | Self::MusicState { .. } => crate::CLIENT_LEVEL_1_5,
            Self::FlockCall { .. } | Self::SoundPlayed { .. } => crate::CLIENT_LEVEL_1_7,
            Self::RoomActivityChanged { state: Some(crate::activities::RoomActivityState {
                activity: crate::activities::RoomActivity::Double { .. }, ..
            }), .. } => crate::CLIENT_LEVEL_1_10,
            Self::IncomingRing { .. } | Self::RingChanged { .. } | Self::RoomActivityChanged { .. } => crate::CLIENT_LEVEL_1_9,
            _ => 0,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_client_message_roundtrip() {
        let msg = ClientMessage::StartScreenShare { epoch: 0,
            codec: VideoCodec::H264,
            width: 1920,
            height: 1080,
            fps: 60,
        };

        let encoded = rmp_serde::to_vec(&msg).unwrap();
        let decoded: ClientMessage = rmp_serde::from_slice(&encoded).unwrap();
        assert_eq!(msg, decoded);
    }

    #[test]
    fn test_server_message_roundtrip() {
        let msg = ServerMessage::KeyframeRequested;
        let encoded = rmp_serde::to_vec(&msg).unwrap();
        let decoded: ServerMessage = rmp_serde::from_slice(&encoded).unwrap();
        assert_eq!(msg, decoded);
    }
}
