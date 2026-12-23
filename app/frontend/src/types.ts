export type Role = 'admin' | 'moderator' | 'member';

/** One signed-in device of the current user. */
export type DeviceSession = { id: string; device_name: string | null; created_at: number; last_seen_at: number; current: boolean };

export interface WinterTreeState {
  season: number;
  today: number;
  ornaments: { user_id: string; display_name: string; day: number; style: string }[];
}

export interface User {
  id: string;
  username: string;
  display_name: string;
  role: Role;
  avatar_url?: string | null;
  status?: UserStatus;
  status_text?: string | null;
}

export interface Channel {
  id: string;
  short_id: number;
  name: string;
  channel_type: 'text' | 'voice';
  position: number;
  topic?: string | null;
  bitrate_kbps: number;
}

export interface AttachmentInfo {
  id: string;
  filename: string;
  size_bytes: number;
  content_type: string;
  url: string;
  width?: number | null;
  height?: number | null;
  /** The server made a 320 px preview. */
  has_thumb?: boolean;
  /** A voice message: its length in milliseconds and its 64-value waveform (0 to 255). */
  duration_ms?: number | null;
  waveform?: number[] | null;
}

/** A recorded voice message, before it is uploaded (Ogg/Opus bytes). */
export interface VoiceNote {
  bytes: number[];
  duration_ms: number;
  waveform: number[];
}

/** The message a reply answers (as the server quotes it). */
export interface ReplyRef {
  message_id: string;
  author_name: string;
  snippet: string;
  deleted?: boolean;
  /** Who wrote the original; null or missing when it was deleted. */
  author_id?: string | null;
}

/** A Windows notification as the interface sends it to the backend (see app/src/notify.rs). */
export interface NoticeTarget {
  kind: 'channel' | 'voice_room' | 'none';
  id?: string;
}

export interface NoticeAction {
  id: 'fly' | 'stay';
  label: string;
}

export interface Notice {
  title: string;
  body: string;
  avatar_user_id?: string | null;
  target: NoticeTarget;
  actions: NoticeAction[];
}

/** A click on a Windows notification: where to go, and the pressed button if any. */
export interface NoticeActivation {
  target: NoticeTarget;
  action: 'fly' | 'stay' | null;
}

export interface ChannelUnread {
  channel_id: string;
  count: number;
  mentions: number;
  first_unread_id?: string | null;
}

export interface Message {
  id: string;
  channel_id: string;
  author_id: string;
  author_name: string;
  content: string;
  attachments: AttachmentInfo[];
  timestamp: number;
  /** The id the author chose when sending; ties a pending message to the stored one. */
  client_msg_id?: string | null;
  edited_at?: number | null;
  reactions?: Reaction[];
  reply_to?: ReplyRef | null;
  /** Ids of the users the text mentions. */
  mentions?: string[];
  /** Omitted once confirmed. Unknown means the acknowledgement was lost, so retry keeps the original id. */
  state?: 'sending' | 'failed' | 'unknown';
  failure?: string;
}

export interface Reaction {
  emoji: string;
  user_ids: string[];
}

export type IncomingMessage = Omit<Message, 'id'> & { message_id: string };
export type HistoryMessage = Omit<Message, 'channel_id'>;
export interface MessageHistory {
  channel_id: string;
  messages: HistoryMessage[];
  has_more: boolean;
}

export interface VoiceParticipant {
  user_id: string;
  peer_id: number;
  username: string;
  channel_id: string;
  is_muted?: boolean;
  is_deafened?: boolean;
  is_speaking?: boolean;
  /** Currently sharing their screen. */
  is_sharing?: boolean;
  /** A moderator silenced this person. */
  server_muted?: boolean;
}

export interface MonitorSource {
  id: number;
  name: string;
  width: number;
  height: number;
  is_primary: boolean;
}

export interface WindowSource {
  id: number;
  title: string;
  app_name: string;
  width: number;
  height: number;
  is_minimized?: boolean;
  /** The program that owns the window, to notice a reused window handle. */
  pid?: number | null;
}

/** `device` is everything the speakers play, voices of the room included. */
export type ShareAudioScope = 'system' | 'window' | 'device';

export type ShareBitrate = 2000 | 4000 | 6000 | 8000 | 10000 | 12000;

export interface ScreenSources {
  monitors: MonitorSource[];
  windows: WindowSource[];
}

/** What the user is watching. */
export interface WatchedShare {
  user_id: string;
  peer_id: number;
}

export interface AdminUser {
  id: string;
  username: string;
  display_name: string;
  role: Role;
  banned: boolean;
  /** When a timed ban ends (unix seconds); null for a permanent one. */
  banned_until?: number | null;
  online: boolean;
  last_seen?: number | null;
}

export interface AuditEntry {
  id: number;
  at: number;
  actor_name: string;
  action: string;
  target?: string | null;
  details?: string | null;
}

export interface ServerOverview {
  version: string;
  uptime_secs: number;
  certificate_fingerprint: string | null;
  quic_port: number;
  http_port: number;
  registration: 'open' | 'invite';
  backups_count: number;
  last_backup_at: number | null;
  last_backup_bytes: number | null;
  backup_dir: string;
  uploads_bytes: number;
  log_dir: string;
}

/** One measurement of the server's health, taken every 5 seconds. */
export interface HealthSample {
  at: number;
  cpu_percent: number;
  rss_bytes: number;
  system_used_bytes: number;
  system_total_bytes: number;
  container_limit_bytes: number | null;
  disk_free_bytes: number;
  sessions: number;
  voice_users: number;
  bytes_in_per_sec: number;
  bytes_out_per_sec: number;
  datagrams_dropped: number;
}

export interface ServerHealth {
  now: HealthSample;
  /** The last hour, oldest first. */
  history: HealthSample[];
  db_bytes: number;
  uploads_bytes: number;
  music_bytes: number;
  uptime_secs: number;
  /** Codes such as `memory-high` and `disk-low`. */
  warnings: string[];
}

export interface SearchHit {
  message_id: string;
  channel_id: string;
  channel_name: string;
  author_id: string;
  author_name: string;
  content: string;
  timestamp: number;
}

export interface Invite {
  code: string;
  created_at: number;
  expires_at: number;
  max_uses: number;
  uses: number;
}

export interface VoiceSettings {
  voice_enhancement: boolean;
  /** Microphone volume multiplier, 1 = unchanged. */
  input_gain: number;
  /** Speech detector loudness threshold in dBFS. */
  vad_threshold_db: number;
  push_to_talk: boolean;
  /** The push-to-talk key is held down right now. */
  key_down: boolean;
  /** Hear your own microphone in the speakers. */
  monitor: boolean;
}

export interface AudioDevice {
  name: string;
  is_default: boolean;
}

export type UserStatus = 'online' | 'idle' | 'donotdisturb' | 'offline';
/** A soundboard sound as the server lists it. */
export interface SoundInfo {
  id: string;
  name: string;
  emoji: string | null;
  uploader_id: string;
  duration_ms: number;
}
/** Someone calls me to a voice room ("Позвать за собой" or "Позвать сюда"). */
export interface FlockCall {
  from_user_id: string;
  from_name: string;
  channel_id: string;
}

export type RingStatus = 'ringing' | 'accepted' | 'declined' | 'busy' | 'do_not_disturb' | 'offline' | 'no_answer' | 'cancelled';
/** Someone rings me; I hear the melody they chose. */
export interface IncomingRing {
  ring_id: string;
  from_user_id: string;
  from_name: string;
  channel_id: string;
  ringtone: string;
}
export interface RingChanged {
  ring_id: string;
  /** The person called. */
  user_id: string;
  status: RingStatus;
}

export type ActivityKind = 'chess' | 'wheel' | 'melody' | 'double';
export type ChessColor = 'white' | 'black';
export type ChessEnd = 'checkmate' | 'resignation' | 'stalemate' | 'repetition' | 'fifty_moves' | 'insufficient_material' | 'agreement';
export type ActivityCommand =
  | { kind: 'start'; activity: ActivityKind }
  | { kind: 'double'; activity_id: string; round: number; action: { kind: string; [field: string]: unknown } }
  | { kind: 'close' | 'chess_stand' | 'chess_resign' | 'chess_draw' | 'chess_decline_draw' | 'chess_rematch' | 'wheel_spin' }
  | { kind: 'chess_time'; base_seconds: number; increment_seconds: number }
  | { kind: 'chess_sit'; color: ChessColor }
  | { kind: 'chess_move'; uci: string }
  | { kind: 'wheel_set'; options: string[] }
  | { kind: 'melody_start'; rounds: number }
  | { kind: 'melody_answer'; round: number; option: number };

export interface ChessClock {
  base_seconds: number;
  increment_seconds: number;
  white_ms: number;
  black_ms: number;
  deadline_ms: number | null;
  flagged: ChessColor | null;
  rematch: ChessColor | null;
}

export interface ChessState {
  clock?: ChessClock | null;
  white: string | null;
  black: string | null;
  fen: string;
  turn: ChessColor;
  check: boolean;
  /** Legal moves in UCI notation; empty when nobody can move. */
  legal: string[];
  moves: string[];
  last: string | null;
  draw_offer: ChessColor | null;
  result: { winner: ChessColor | null; reason: ChessEnd } | null;
}
export interface WheelState {
  options: string[];
  spin: { spin_id: string; index: number; by: string; at_server_ms: number; duration_ms: number } | null;
}
export interface MelodyState {
  phase: 'lobby' | 'countdown' | 'playing' | 'reveal' | 'finished';
  round: number;
  rounds: number;
  options: string[];
  /** Known once the round is over. */
  correct: number | null;
  ends_at_server_ms: number;
  phase_ms: number;
  scores: { user_id: string; points: number; answered: boolean; option: number | null }[];
}
export interface RoomActivityState {
  activity_id: string;
  started_by: string;
  activity: { kind: 'double'; view: import('./components/activities/doubleTypes').DoubleView } | ({ kind: 'chess' } & ChessState) | ({ kind: 'wheel' } & WheelState) | ({ kind: 'melody' } & MelodyState);
}
export interface RoomActivityEvent { channel_id: string; state: RoomActivityState | null; server_ms: number }

export interface SessionEvents {
  authenticated: {
    voice_uuid?: string | null;
    session_generation?: number;
    session_peer_id: number;
    user_id: string;
    channels: { id: string; short_id: number }[];
    initial_state: {
      features?: string[];
      activities?: { user_id: string; game: string }[];
      channels: Channel[];
      online_users: User[];
      offline_users?: User[];
      voice_states: (Omit<VoiceParticipant, 'is_muted' | 'is_deafened' | 'is_sharing'> & {
        muted: boolean; deafened: boolean; sharing_screen: boolean;
      })[];
      unread?: ChannelUnread[];
    };
  };
  'new-message': IncomingMessage;
  'activity-changed': { user_id: string; game: string | null };
  'flock-call': FlockCall;
  'incoming-ring': IncomingRing;
  'ring-changed': RingChanged;
  'room-activity': RoomActivityEvent;
  'sound-played': { sound_id: string; user_id: string };
  'message-rejected': { client_msg_id: string; code: number; message: string };
  'user-speaking': { peer_id: number; is_speaking: boolean };
  'voice-levels': { levels: [peerId: number, level: number][] };
  'local-speaking': boolean;
  'ping-rtt': { rtt_ms: number };
  'tofu-required': { hostname: string; fingerprint: string };
  'tofu-mismatch': { hostname: string; expected: string; actual: string };
  'invite-link': string;
  'reconnect-attempt': { attempt: number; retry_in_secs: number };
  'channel-created': { channel: Channel };
  'user-joined-voice': VoiceParticipant;
  'user-left-voice': { user_id: string; peer_id: number; channel_id: string };
  'message-edited': { message_id: string; channel_id: string; content: string; edited_at: number };
  'message-deleted': { message_id: string; channel_id: string };
  'reaction-changed': { message_id: string; channel_id: string; user_id: string; emoji: string; added: boolean };
  'user-typing': { channel_id: string; user_id: string; username: string };
  'role-changed': { user_id: string; role: Role };
  'user-profile-changed': { user_id: string; display_name: string };
  'channel-updated': { channel: Channel };
  'channel-deleted': { channel_id: string };
  'user-voice-state-changed': { peer_id: number; muted: boolean; deafened: boolean };
  'screen-share-started': { user_id: string; peer_id: number; width: number; height: number; fps: number };
  'screen-share-stopped': { peer_id: number; reason?: string };
  /** Our own share ended by itself (capture failed, window closed). */
  'screen-share-ended': string | { generation: number; reason: string };
  /** The sound of the shared screen could not be captured; the picture still goes out. */
  'screen-audio-failed': { generation: number; reason: string };
  'screen-audio-source': { generation: number; source: 'all-except-self' | 'only-process' | 'device' };
  /** Our own share's measured frame rate and bitrate, about once every two seconds. */
  'screen-share-stats': {
    generation: number; captured_fps: number; sent_fps: number; encode_ms: number; bitrate_kbps: number; target_fps: number;
    fresh_frames?: number; attempted_frames?: number; skipped_frames?: number;
    encoded_fps?: number; width?: number; height?: number; target_bitrate_kbps?: number; dropped_frames?: number;
    /** Pictures replaced by a newer one before the encoder was free. */
    replaced_frames?: number;
    /** Somebody watches; without viewers no video is sent. */
    watched?: boolean;
    picture?: 'waiting' | 'black' | 'live';
  };
  /** Answer to `probe_screen_shares`: whether that person shares a screen now. */
  'screen-share-state': { peer_id: number; sharing: boolean };
  /** Video messages no longer reach this page; only a new subscription helps. */
  'screen-viewer-stuck': { peer_id: number };
  'screen-viewer-stats': { peer_id: number; received_fps: number; dropped_frames: number; keyframe_requests: number; bitrate_kbps: number };
  /** The computer could not keep up with 60 FPS; the share went on at 30. */
  'screen-share-fps-fallback': { generation: number; fps: number };
  'presence-update': { user_id: string; status: UserStatus; status_text?: string | null };
  'avatar-changed': { user_id: string; avatar_url: string | null };
  'join-sound-changed': { user_id: string };
  /** The tray menu asked to mute or unmute. */
  'tray-toggle-mute': null;
  'server-mute-changed': { peer_id: number; server_muted: boolean };
  'voice-kicked': { channel_id: string };
  'voice-moved': { channel_id: string };
  /** Level of the processed microphone, about 25 times a second during a call. */
  'mic-level': { db: number; speaking: boolean };
  /** A system-wide mute or deafen key was pressed. */
  hotkey: 'toggle_mute' | 'toggle_deafen';
  /** The push-to-talk key went down (`pressed`) or up; sent only when its state changes. */
  'push-to-talk': { pressed: boolean };
  'mic-test': { phase: 'recording' | 'playing' | 'done'; seconds?: number; error?: string };
  'voice-quality': { peer_id: number; quality: 'good' | 'fair' | 'poor'; loss: number }[];
  'connection-lost': string;
  reconnecting: null;
  reconnected: null;
  'reconnect-failed': string;
  'server-error': { code: number; message: string };
  'audio-device-lost': null;
  'audio-device-failed': null;
  'audio-processing-failed': { message: string };
  'audio-device-fallback': { kind: 'input' | 'output'; wanted: string };
}

export interface AudioDevices {
  inputs: AudioDevice[];
  outputs: AudioDevice[];
  /** What the backend uses; null = system default. */
  selected_input: string | null;
  selected_output: string | null;
}

export interface SessionSnapshot {
  session_generation?: number;
  connected: boolean;
  user_id: string;
  session_peer_id: number;
  current_voice_channel: number | null;
  muted: boolean;
  deafened: boolean;
  pending_tofu: { hostname: string; fingerprint: string } | null;
  initial_state: SessionEvents['authenticated']['initial_state'] | null;
}

// Room music (mirrors finch-protocol MusicTrack, MusicRoomState and MusicCommand).
export interface MusicTrack {
  id: string;
  uploader_id: string;
  title: string;
  artist: string | null;
  duration_ms: number;
  size_bytes: number;
  format: string;
  temporary: boolean;
  created_at: number;
}

export interface MusicQueueEntry {
  entry_id: string;
  track: MusicTrack;
  added_by: string;
}

export interface MusicPlaying {
  entry: MusicQueueEntry;
  position_ms: number;
  at_server_ms: number;
  paused: boolean;
}

export interface MusicRoomState {
  queue: MusicQueueEntry[];
  playing: MusicPlaying | null;
}

export type MusicCommand =
  | { kind: 'enqueue'; track_id: string }
  | { kind: 'pause' }
  | { kind: 'resume' }
  | { kind: 'skip' }
  | { kind: 'seek'; position_ms: number }
  | { kind: 'remove'; entry_id: string }
  | { kind: 'clear' };

/** Events for the room music player. Kept apart from `SessionEvents`, which every session handler must cover. */
export interface MusicEvents {
  'music-state': { channel_id: string; state: MusicRoomState; server_ms: number };
  'music-error': { message: string };
}

export type ActivityPeriod = '7' | '30' | 'all' | 'year';

export interface MemberActivitySummary {
  games?: { game: string; seconds: number }[];
  recap?: { year: number; companion: string | null; favorite_channel: string | null; busiest_day: string | null };
  user_id: string;
  username: string;
  display_name: string;
  online_seconds: number;
  voice_seconds: number;
  message_count: number;
}
