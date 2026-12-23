import { nativeSessionGeneration } from '../stores/sessionOwner';
import { Channel as IpcChannel, invoke } from '@tauri-apps/api/core';
import { disable, enable, isEnabled } from '@tauri-apps/plugin-autostart';
import { listen, type UnlistenFn } from '@tauri-apps/api/event';
import type { ActivityPeriod, MemberActivitySummary, WinterTreeState } from '../types';
import type { Notice, AuditEntry, DeviceSession, Role, SearchHit, ServerHealth, ServerOverview,UserStatus, AdminUser, Channel, IncomingMessage, Invite, MessageHistory, ScreenSources, User, AudioDevices, VoiceSettings, VoiceParticipant, SessionEvents, SessionSnapshot, ActivityCommand, MusicCommand, MusicEvents, MusicTrack, SoundInfo, AttachmentInfo, VoiceNote } from '../types';

const isTauri = () => typeof window !== 'undefined' && '__TAURI_INTERNALS__' in window;

export interface ClientUpdate { version: string; notes: string; installed: boolean }
export interface UpdateProgress { downloaded: number; total: number | null }

let browserToken: string | null = null;
let browserServerUrl = 'https://127.0.0.1:8443';
let browserUser: User | null = null;

export type DownloadProgress = { received: number; total: number | null };

async function browserTree(style?: string): Promise<WinterTreeState> {
  const response = await fetch(`${browserServerUrl}/api/winter-tree`, {
    method: style === undefined ? 'GET' : 'POST',
    headers: { Authorization: `Bearer ${browserToken}`, 'Content-Type': 'application/json' },
    body: style === undefined ? undefined : JSON.stringify({ style }),
  });
  if (!response.ok) throw new Error(`HTTP ${response.status}`);
  return response.json();
}

// A reopened webview must not reuse attempts from the same native login.
let voiceAttempt = Date.now() * 1000;
const roomOperation = () => ({ expectedSession: nativeSessionGeneration(), attempt: ++voiceAttempt });

export interface DirectThread { peer_id: string; last_id: number; unread: number }
export interface DirectMessage { id: number; sender_id: string; recipient_id: string; body: string; created_at: number }

async function direct<T>(owner: string, command: string, args: Record<string, unknown>, path: string, data?: object): Promise<T> {
  if (isTauri()) return invoke<T>(command, { owner, generation: nativeSessionGeneration(), ...args });
  if (!browserToken || owner !== browserUser?.id) throw new Error('Session changed');
  const res = await fetch(`${browserServerUrl}/api/direct${path}`, {
    method: data ? 'POST' : 'GET', cache: 'no-store',
    headers: { Authorization: `Bearer ${browserToken}`, 'Content-Type': 'application/json' },
    body: data && JSON.stringify(data),
  });
  if (!res.ok) throw new Error(`HTTP ${res.status}`);
  return res.status === 204 ? undefined as T : res.json();
}

export interface DoubleProvider { configured: boolean; model: string | null; endpoint: string | null; used: number; limit: number }

export const api = {
  doubleConfig: async (owner: string, generation: number | null, request: Record<string, unknown>): Promise<DoubleProvider> => {
    if (isTauri()) return invoke('double_config', { owner, generation, request });
    if (!browserToken || owner !== browserUser?.id || generation !== nativeSessionGeneration()) throw new Error('Session changed');
    const res = await fetch(browserServerUrl + '/api/admin/doubles', { method: 'POST', cache: 'no-store',
      headers: { Authorization: 'Bearer ' + browserToken, 'Content-Type': 'application/json' }, body: JSON.stringify(request) });
    if (!res.ok) throw new Error('HTTP ' + res.status);
    return res.json();
  },
  directInbox: (owner: string) => direct<DirectThread[]>(owner, 'direct_inbox', {}, ''),
  directHistory: (owner: string, peer: string, before?: number) =>
    direct<DirectMessage[]>(owner, 'direct_history', { peer, before }, '/' + encodeURIComponent(peer) + (before ? '?before=' + before : '')),
  directSend: (owner: string, peer: string, body: string, nonce: string) =>
    direct<DirectMessage>(owner, 'direct_send', { peer, body, nonce }, '/' + encodeURIComponent(peer), { body, nonce }),
  directRead: (owner: string, peer: string, id: number) =>
    direct<void>(owner, 'direct_read', { peer, id }, '/' + encodeURIComponent(peer) + '/read/' + id, {}),
  winterTree: (): Promise<WinterTreeState> => isTauri() ? invoke('winter_tree') : browserTree(),
  decorateTree: (style: string): Promise<WinterTreeState> => isTauri() ? invoke('decorate_tree', { style }) : browserTree(style),
  setActivitySharing: async (sessionGeneration: number, peerId: number, enabled: boolean, revision: number, trackGames = false): Promise<void> => {
    if (isTauri()) await invoke('set_activity_sharing', { sessionGeneration, peerId, enabled, revision, trackGames });
  },
  // Auth
  login: async (serverUrl: string, username: string, password: string, remember = false): Promise<User> => {
    if (isTauri()) {
      return invoke('login', { serverUrl, username, password, remember });
    }
    const cleanUrl = serverUrl.replace(/\/+$/, '');
    const resp = await fetch(`${cleanUrl}/api/auth/login`, {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ username, password }),
    });
    if (!resp.ok) {
      const err = await resp.text();
      throw new Error(`Login failed: ${err}`);
    }
    const data = await resp.json();
    browserToken = data.token;
    browserServerUrl = cleanUrl;
    browserUser = data.user;
    return data.user;
  },

  register: async (serverUrl: string, username: string, displayName: string, password: string, inviteCode?: string, remember = false): Promise<User> => {
    if (isTauri()) {
      return invoke('register', { serverUrl, username, displayName, password, inviteCode: inviteCode || null, remember });
    }
    const cleanUrl = serverUrl.replace(/\/+$/, '');
    const resp = await fetch(`${cleanUrl}/api/auth/register`, {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ username, display_name: displayName, password, invite_code: inviteCode || null }),
    });
    if (!resp.ok) {
      const err = await resp.text();
      throw new Error(`Registration failed: ${err}`);
    }
    const data = await resp.json();
    browserToken = data.token;
    browserServerUrl = cleanUrl;
    browserUser = data.user;
    return data.user;
  },

  resumeSession: async (serverUrl: string, username: string): Promise<User | null> => {
    if (isTauri()) return invoke('resume_session', { serverUrl, username });
    return null;
  },

  /** Stop waiting out the reconnect pause and try again now. */
  reconnectNow: async (): Promise<void> => {
    if (isTauri()) await invoke('reconnect_now');
  },

  /** Ends the session this device holds without revoking it on the server; the stored token stays. */
  discardSession: async (): Promise<void> => {
    if (isTauri()) await invoke('discard_session');
  },

  logout: async (): Promise<void> => {
    if (isTauri()) {
      return invoke('logout');
    }
    try {
      if (browserToken) {
        const response = await fetch(`${browserServerUrl}/api/auth/logout`, {
          method: 'POST', headers: { Authorization: `Bearer ${browserToken}` },
        });
        if (!response.ok && response.status !== 401) throw new Error(`Logout failed: ${response.status}`);
      }
    } finally {
      browserToken = null;
      browserUser = null;
    }
  },

  getCurrentUser: async (): Promise<User | null> => {
    if (isTauri()) {
      return invoke('get_current_user');
    }
    return browserUser;
  },

  getSessionSnapshot: async (): Promise<SessionSnapshot | null> => {
    if (isTauri()) return invoke('get_session_snapshot');
    return null;
  },

  browserFeatures: async (): Promise<string[] | null> => {
    if (isTauri() || !browserToken) return null;
    const response = await fetch(`${browserServerUrl}/api/state`, { headers: { Authorization: `Bearer ${browserToken}` } });
    if (!response.ok) return null;
    const state: { features?: string[] } = await response.json();
    return (state.features ?? []).filter((name) => ['member_activity', 'game_stats', 'long_chat_messages', 'winter_tree', 'direct_messages', 'double_game'].includes(name));
  },

  memberActivity: async (period: ActivityPeriod): Promise<MemberActivitySummary[]> => {
    if (isTauri()) return invoke('member_activity', { period });
    const response = await fetch(`${browserServerUrl}/api/activity?period=${period}`, { headers: { Authorization: `Bearer ${browserToken}` } });
    if (!response.ok) throw new Error(`HTTP ${response.status}`);
    return response.json();
  },

  trustFingerprint: async (hostname: string, fingerprint: string): Promise<void> => {
    if (isTauri()) {
      return invoke('trust_fingerprint', { hostname, fingerprint });
    }
  },

  forgetServerFingerprint: async (hostname: string): Promise<void> => {
    if (isTauri()) return invoke('forget_server_fingerprint', { hostname });
  },

  // Channels & Chat
  listChannels: async (): Promise<Channel[]> => {
    if (isTauri()) {
      return invoke('list_channels');
    }
    const resp = await fetch(`${browserServerUrl}/api/channels`, {
      headers: { Authorization: `Bearer ${browserToken}` },
    });
    if (!resp.ok) throw new Error(`Failed to list channels: ${resp.status}`);
    return resp.json();
  },

  createChannel: async (name: string, channelType: string, topic?: string, bitrateKbps?: number): Promise<Channel> => {
    if (isTauri()) {
      return invoke('create_channel', { name, channelType, topic, bitrateKbps });
    }
    const resp = await fetch(`${browserServerUrl}/api/channels`, {
      method: 'POST',
      headers: {
        'Content-Type': 'application/json',
        Authorization: `Bearer ${browserToken}`,
      },
      body: JSON.stringify({ name, channel_type: channelType, topic, bitrate_kbps: bitrateKbps }),
    });
    if (!resp.ok) throw new Error(`Failed to create channel: ${resp.status}`);
    return resp.json();
  },

  fetchChannelMessages: async (channelId: string, before?: number, limit?: number, beforeId?: string, attachmentsOnly = false): Promise<MessageHistory> => {
    if (isTauri()) {
      return invoke('fetch_channel_messages', { channelId, before, beforeId, limit, attachmentsOnly });
    }
    let url = `${browserServerUrl}/api/channels/${channelId}/messages?limit=${limit || 50}`;
    if (before) url += `&before=${before}`;
    if (attachmentsOnly) url += '&attachments_only=true';
    if (beforeId) url += `&before_id=${beforeId}`;
    const resp = await fetch(url, {
      headers: { Authorization: `Bearer ${browserToken}` },
    });
    if (!resp.ok) throw new Error(`Failed to fetch messages: ${resp.status}`);
    return resp.json();
  },

  sendTextMessage: async (channelId: string, content: string, attachments?: string[], clientMsgId?: string, replyTo?: string): Promise<void> => {
    if (isTauri()) {
      return invoke('send_text_message', { channelId, content, attachments, clientMsgId, replyTo });
    }
    // In browser environment, broadcast or notify
    console.info(`[Browser mode] Simulated message sent to ${channelId}: ${content}`);
  },

  /** Voice messages are recorded by the app (never in a browser): start, end with the bytes, or cancel. */
  voiceNoteStart: (): Promise<void> => invoke('voice_note_start'),
  voiceNoteStop: (): Promise<VoiceNote> => invoke('voice_note_stop'),
  voiceNoteCancel: (): Promise<void> => invoke('voice_note_cancel'),
  uploadVoiceNote: (data: number[], durationMs: number, waveform: number[]): Promise<AttachmentInfo> =>
    invoke('upload_voice_note', { data, durationMs, waveform }),

  uploadFile: async (filename: string, contentType: string, data: number[]): Promise<any> => {
    if (isTauri()) {
      return invoke('upload_file', { filename, contentType, data });
    }
    const blob = new Blob([new Uint8Array(data)], { type: contentType });
    const formData = new FormData();
    formData.append('file', blob, filename);
    const resp = await fetch(`${browserServerUrl}/api/files/upload`, {
      method: 'POST',
      headers: { Authorization: `Bearer ${browserToken}` },
      body: formData,
    });
    if (!resp.ok) throw new Error(`Upload failed: ${resp.status}`);
    return resp.json();
  },

  /** The bytes of an attachment. */
  serverInfo: async (): Promise<{ server_url: string | null; hostname: string | null; fingerprint: string | null }> => {
    if (isTauri()) return invoke('server_info');
    return { server_url: null, hostname: null, fingerprint: null };
  },

  /** The invite link that started the app, handed over once; null when there is none. */
  takeInviteLink: async (): Promise<string | null> => {
    if (isTauri()) return invoke('take_invite_link');
    return null;
  },

  autostartEnabled: async (): Promise<boolean> => {
    if (isTauri()) return isEnabled();
    return false;
  },

  setAutostart: async (on: boolean): Promise<void> => {
    if (isTauri()) {
      if (on) await enable(); else await disable();
    }
  },

  uploadAvatar: async (data: number[], contentType: string): Promise<User> => {
    if (isTauri()) return invoke('upload_avatar', { data, contentType });
    throw new Error('Pictures need the desktop app');
  },

  removeAvatar: async (): Promise<void> => {
    if (isTauri()) return invoke('remove_avatar');
  },

  downloadAvatar: async (userId: string): Promise<ArrayBuffer> => {
    if (isTauri()) return invoke('download_avatar', { userId });
    throw new Error('Pictures need the desktop app');
  },

  uploadJoinSound: async (bytes: Uint8Array): Promise<void> => {
    if (isTauri()) return invoke('upload_join_sound', { data: Array.from(bytes) });
    throw new Error('Join sounds need the desktop app');
  },

  removeJoinSound: async (): Promise<void> => {
    if (isTauri()) return invoke('remove_join_sound');
  },

  /** A user's join sound as WAV bytes, or null when they have none. */
  downloadJoinSound: async (userId: string): Promise<ArrayBuffer | null> => {
    if (!isTauri()) return null;
    const bytes = await invoke<ArrayBuffer>('download_join_sound', { userId });
    return bytes.byteLength === 0 ? null : bytes;
  },

  setStatus: async (status: UserStatus, text: string | null): Promise<void> => {
    if (isTauri()) return invoke('set_status', { status, text });
  },

  /** Seconds since the last keyboard or mouse input on this computer. */
  systemIdleSeconds: async (): Promise<number> => {
    if (isTauri()) return invoke('system_idle_seconds');
    return 0;
  },

  markChannelRead: async (channelId: string, messageId: string): Promise<void> => {
    if (isTauri()) {
      return invoke('mark_channel_read', { channelId, messageId });
    }
  },

  downloadThumb: async (id: string): Promise<ArrayBuffer> => {
    if (isTauri()) {
      return invoke('download_thumb', { id });
    }
    const resp = await fetch(`${browserServerUrl}/api/files/${id}/thumb`, { headers: { Authorization: `Bearer ${browserToken}` } });
    if (!resp.ok) throw new Error(`Preview failed: ${resp.status}`);
    return resp.arrayBuffer();
  },

  downloadFile: async (id: string, onProgress?: (progress: DownloadProgress) => void): Promise<ArrayBuffer> => {
    if (isTauri()) {
      if (!onProgress) return invoke('download_file', { id });
      const progress = new IpcChannel<[number, number | null]>();
      progress.onmessage = ([received, total]) => onProgress({ received, total });
      return invoke('download_file_with_progress', { id, onProgress: progress });
    }
    const resp = await fetch(`${browserServerUrl}/api/files/${id}`, { headers: { Authorization: `Bearer ${browserToken}` } });
    if (!resp.ok) throw new Error(`Download failed: ${resp.status}`);
    if (!onProgress || !resp.body) return resp.arrayBuffer();

    const total = Number(resp.headers.get('Content-Length')) || null;
    const reader = resp.body.getReader();
    const chunks: Uint8Array[] = [];
    let received = 0;
    onProgress({ received, total });
    try {
      for (;;) {
        const { done, value } = await reader.read();
        if (done) break;
        chunks.push(value);
        received += value.byteLength;
        onProgress({ received, total });
      }
    } finally {
      reader.releaseLock();
    }
    const data = new Uint8Array(received);
    let offset = 0;
    for (const chunk of chunks) {
      data.set(chunk, offset);
      offset += chunk.byteLength;
    }
    return data.buffer;
  },

  editMessage: async (messageId: string, content: string): Promise<void> => {
    if (isTauri()) {
      return invoke('edit_message', { messageId, content });
    }
  },

  deleteMessage: async (messageId: string): Promise<void> => {
    if (isTauri()) {
      return invoke('delete_message', { messageId });
    }
  },

  setReaction: async (messageId: string, emoji: string, on: boolean): Promise<void> => {
    if (isTauri()) {
      return invoke('set_reaction', { messageId, emoji, on });
    }
  },

  sendTyping: async (channelId: string): Promise<void> => {
    if (isTauri()) {
      return invoke('send_typing', { channelId });
    }
  },

  updateProfile: async (displayName: string): Promise<User> => {
    if (isTauri()) {
      return invoke('update_profile', { displayName });
    }
    throw new Error('Profile changes need the desktop app');
  },

  changePassword: async (currentPassword: string, newPassword: string): Promise<void> => {
    if (isTauri()) {
      return invoke('change_password', { currentPassword, newPassword });
    }
    throw new Error('Password changes need the desktop app');
  },

  listSessions: async (): Promise<DeviceSession[]> => {
    if (isTauri()) {
      return invoke('list_sessions');
    }
    return [];
  },

  endSession: async (sessionId: string): Promise<void> => {
    if (isTauri()) {
      return invoke('end_session', { sessionId });
    }
  },

  endOtherSessions: async (): Promise<void> => {
    if (isTauri()) {
      return invoke('end_other_sessions');
    }
  },

  // Voice
  joinVoiceChannel: async (channelId: string, shortId: number): Promise<void> => {
    if (isTauri()) {
      return invoke('join_voice_channel', { channelId, shortId, ...roomOperation() });
    }
  },

  leaveVoiceChannel: async (): Promise<void> => {
    if (isTauri()) {
      return invoke('leave_voice_channel', roomOperation());
    }
  },

  setVoiceState: async (muted: boolean, deafened: boolean): Promise<void> => {
    if (isTauri()) {
      return invoke('set_voice_state', { muted, deafened });
    }
  },

  getAudioDevices: async (): Promise<AudioDevices> => {
    if (isTauri()) {
      return invoke('get_audio_devices');
    }
    return { inputs: [], outputs: [], selected_input: null, selected_output: null };
  },

  /** Choose microphone and speakers (null = system default); reopens the streams if in a call. */
  setAudioDevices: async (input: string | null, output: string | null): Promise<void> => {
    if (isTauri()) {
      return invoke('set_audio_devices', { input, output });
    }
  },

  startAudioDiagnostics: async (): Promise<void> => {
    if (isTauri()) return invoke('start_audio_diagnostics');
    throw new Error('Audio diagnostics need the desktop app');
  },

  stopAudioDiagnostics: async (): Promise<void> => {
    if (isTauri()) return invoke('stop_audio_diagnostics');
    throw new Error('Audio diagnostics need the desktop app');
  },

  getAudioDiagnostics: async (): Promise<string> => {
    if (isTauri()) return invoke('get_audio_diagnostics');
    throw new Error('Audio diagnostics need the desktop app');
  },

  // Administration
  createInvite: async (maxUses: number, expiresHours: number): Promise<Invite> => {
    if (isTauri()) {
      return invoke('create_invite', { maxUses, expiresHours });
    }
    throw new Error('Administration needs the desktop app');
  },

  listInvites: async (): Promise<Invite[]> => {
    if (isTauri()) {
      return invoke('list_invites');
    }
    return [];
  },

  revokeInvite: async (code: string): Promise<void> => {
    if (isTauri()) {
      return invoke('revoke_invite', { code });
    }
  },

  adminUsers: async (): Promise<AdminUser[]> => {
    if (isTauri()) {
      return invoke('admin_users');
    }
    return [];
  },

  setUserRole: async (userId: string, role: Role): Promise<void> => {
    if (isTauri()) {
      return invoke('set_user_role', { userId, role });
    }
  },

  kickUser: async (userId: string): Promise<void> => {
    if (isTauri()) {
      return invoke('kick_user', { userId });
    }
  },

  banUser: async (userId: string, durationSecs?: number): Promise<void> => {
    if (isTauri()) {
      return invoke('ban_user', { userId, durationSecs });
    }
  },

  auditLog: async (before?: number, limit = 50): Promise<AuditEntry[]> => {
    if (isTauri()) return invoke('audit_log', { before, limit });
    return [];
  },

  serverOverview: async (): Promise<ServerOverview> => {
    if (isTauri()) return invoke('server_overview');
    throw new Error('The server page needs the desktop app');
  },

  serverHealth: async (): Promise<ServerHealth> => {
    if (isTauri()) return invoke('server_health');
    throw new Error('The health panel needs the desktop app');
  },

  setRegistration: async (mode: 'open' | 'invite'): Promise<void> => {
    if (isTauri()) return invoke('set_registration', { mode });
  },

  backupNow: async (): Promise<void> => {
    if (isTauri()) return invoke('backup_now');
  },

  moderateVoice: async (userId: string, action: 'kick' | 'mute' | 'unmute', peerId: number): Promise<void> => {
    if (isTauri()) return invoke('moderate_voice', { userId, action, peerId });
  },

  moveVoice: async (userId: string, peerId: number, channelId: string): Promise<void> => {
    if (isTauri()) return invoke('move_voice', { userId, peerId, channelId });
  },

  searchMessages: async (text: string, channelId?: string, offset = 0, limit = 30): Promise<SearchHit[]> => {
    if (isTauri()) return invoke('search_messages', { text, channelId, offset, limit });
    return [];
  },

  unbanUser: async (userId: string): Promise<void> => {
    if (isTauri()) {
      return invoke('unban_user', { userId });
    }
  },

  /** A new temporary password for a member, returned once. */
  resetPassword: async (userId: string): Promise<string> => {
    if (isTauri()) return invoke<string>('reset_user_password', { userId });
    return '';
  },

  updateChannel: async (channelId: string, name?: string, topic?: string): Promise<void> => {
    if (isTauri()) {
      return invoke('update_channel', { channelId, name: name ?? null, topic: topic ?? null });
    }
  },

  deleteChannel: async (channelId: string): Promise<void> => {
    if (isTauri()) {
      return invoke('delete_channel', { channelId });
    }
  },

  reorderChannels: async (channelIds: string[]): Promise<void> => {
    if (isTauri()) {
      return invoke('reorder_channels', { channelIds });
    }
  },

  processLoopbackSupported: async (): Promise<boolean> => {
    if (isTauri()) return invoke('process_loopback_supported');
    return false;
  },

  // Screen sharing
  listScreenSources: async (): Promise<ScreenSources> => {
    if (isTauri()) {
      return invoke('list_screen_sources');
    }
    return { monitors: [], windows: [] };
  },

  startScreenShare: async (kind: 'monitor' | 'window' | 'game', id: number, withAudio = false, audioScope: import('../types').ShareAudioScope = 'system', fps: 30 | 60 = 30, bitrateKbps: import('../types').ShareBitrate | undefined, attemptId: number, expectedSession: number | null, expectedPid?: number): Promise<number | void> => {
    if (isTauri()) {
      return invoke('start_screen_share', { kind, id, withAudio, audioScope, fps, bitrateKbps, attemptId, expectedSession, expectedPid });
    }
  },

  /** Ask who shares in the room we are in; each answer comes as a `screen-share-state` event. */
  probeScreenShares: async (peers: [userId: string, peerId: number][]): Promise<void> => {
    if (isTauri()) await invoke('probe_screen_shares', { peers });
  },

  cancelScreenShare: async (attemptId: number): Promise<void> => {
    if (isTauri()) await invoke('cancel_screen_share', { attemptId });
  },

  stopScreenShare: async (): Promise<void> => {
    if (isTauri()) {
      return invoke('stop_screen_share');
    }
  },

  subscribeScreenShare: async (targetUserId: string, targetPeerId: number, request: {
    attemptId: number; expectedSession: number | null; receiver: Promise<IpcChannel<ArrayBuffer> | null>; valid: () => boolean;
  }): Promise<void> => {
    if (isTauri()) {
      const onFrame = await request.receiver;
      if (!request.valid()) return;
      if (!onFrame) throw new Error('screen-decoder-unavailable');
      return invoke('subscribe_screen_share', {
        targetUserId, targetPeerId, onFrame, attemptId: request.attemptId, expectedSession: request.expectedSession,
      });
    }
  },

  unsubscribeScreenShare: async (targetUserId: string, targetPeerId: number, attemptId: number): Promise<void> => {
    if (isTauri()) {
      return invoke('unsubscribe_screen_share', { targetUserId, targetPeerId, attemptId });
    }
  },

  setSpeakerVolume: async (peerId: number, volume: number): Promise<void> => {
    if (isTauri()) {
      return invoke('set_speaker_volume', { peerId, volume });
    }
  },

  /** Spatial audio on (each voice from its own side) or off (plain mono). */
  setSpatialAudio: async (enabled: boolean): Promise<void> => {
    if (isTauri()) {
      return invoke('set_spatial_audio', { enabled });
    }
  },

  /** Where a voice sits: -1 left, 0 centre, 1 right. */
  setSpeakerPan: async (peerId: number, pan: number): Promise<void> => {
    if (isTauri()) {
      return invoke('set_speaker_pan', { peerId, pan });
    }
  },

  /** A Windows notification with the sender's picture (PNG bytes, optional). Rejects on other systems. */
  notify: async (notice: Notice, avatarPng: ArrayBuffer | null): Promise<void> => {
    if (isTauri()) return invoke('notify', { notice, avatarPng: avatarPng ? Array.from(new Uint8Array(avatarPng)) : null });
    throw new Error('Notifications need the desktop app');
  },
  setTrayState: async (state: 'idle' | 'voice' | 'speaking' | 'muted' | 'live', language: 'ru' | 'en' = 'ru'): Promise<void> => {
    if (isTauri()) return invoke('set_tray_state', { state, language });
  },

  setAttention: async (mentions: number, language: 'ru' | 'en' = 'ru'): Promise<void> => {
    if (isTauri()) return invoke('set_attention', { mentions, language });
  },

  appVersion: async (): Promise<string> => {
    if (isTauri()) return invoke('app_version');
    return 'dev';
  },

  checkUpdate: async (): Promise<ClientUpdate | null> => {
    if (isTauri()) return invoke('check_update');
    return null;
  },

  prepareUpdate: async (version: string, onProgress: (value: UpdateProgress) => void): Promise<void> => {
    if (!isTauri()) return;
    const progress = new IpcChannel<UpdateProgress>();
    progress.onmessage = onProgress;
    return invoke('prepare_update', { version, progress });
  },

  installUpdate: async (version: string, installed: boolean): Promise<void> => {
    if (isTauri()) return invoke('install_update', { version, installed });
  },

  testMicrophone: async (seconds = 3): Promise<void> => {
    if (isTauri()) {
      return invoke('test_microphone', { seconds });
    }
  },

  captureThumbnail: async (kind: 'monitor' | 'window', id: number, maxWidth = 320): Promise<ArrayBuffer> => {
    if (isTauri()) {
      return invoke('capture_thumbnail', { kind, id, maxWidth });
    }
    throw new Error('Previews need the desktop app');
  },

  getVoiceSettings: async (): Promise<VoiceSettings> => {
    if (isTauri()) {
      return invoke('get_voice_settings');
    }
    return { input_gain: 1, vad_threshold_db: -45, push_to_talk: false, key_down: false, monitor: false, voice_enhancement: true };
  },

  setVoiceSettings: async (settings: VoiceSettings): Promise<void> => {
    if (isTauri()) {
      return invoke('set_voice_settings', { settings });
    }
  },

  /** Push-to-talk key such as "F8" or "Control+Space"; null removes it. Works in the background. */
  setPushToTalkKey: async (key: string | null): Promise<void> => {
    if (isTauri()) {
      return invoke('set_hotkey', { action: 'push_to_talk', key });
    }
  },

  /** System-wide key that toggles the microphone or all sound; null removes it. */
  setHotkey: async (action: 'toggle_mute' | 'toggle_deafen' | 'overlay', key: string | null): Promise<void> => {
    if (isTauri()) {
      return invoke('set_hotkey', { action, key });
    }
  },

  // Room music
  musicLibrary: async (): Promise<MusicTrack[]> => {
    if (isTauri()) return invoke<MusicTrack[]>('music_library');
    return [];
  },
  /** The file goes up as raw bytes; the server reads its tags and length. `keep` = stays in the library. */
  musicUpload: async (file: File, keep: boolean): Promise<MusicTrack> => {
    if (!isTauri()) throw new Error('Music upload needs the desktop app');
    const bytes = await file.arrayBuffer();
    return invoke<MusicTrack>('music_upload', bytes, {
      headers: { 'x-finch-file-name': encodeURIComponent(file.name), 'x-finch-keep': keep ? 'true' : 'false' },
    });
  },
  musicDelete: async (trackId: string): Promise<void> => {
    if (isTauri()) return invoke('music_delete_track', { trackId });
  },
  musicCommand: async (command: MusicCommand): Promise<void> => {
    if (isTauri()) return invoke('music_command', { command });
  },
  callFlock: async (targetChannel: string): Promise<void> => {
    if (isTauri()) return invoke('call_flock', { targetChannel });
  },
  callUser: async (userId: string): Promise<void> => {
    if (isTauri()) return invoke('call_user', { userId });
  },
  /** Ring someone until they answer; `ringtone` is a built-in melody or `sound:<soundboard id>`. */
  ringUser: async (userId: string, ringtone: string): Promise<void> => {
    if (isTauri()) return invoke('ring_user', { userId, ringtone });
  },
  cancelRing: async (ringId: string): Promise<void> => {
    if (isTauri()) return invoke('cancel_ring', { ringId });
  },
  answerRing: async (ringId: string, accept: boolean): Promise<void> => {
    if (isTauri()) return invoke('answer_ring', { ringId, accept });
  },
  roomActivity: async (command: ActivityCommand): Promise<void> => {
    if (isTauri()) return invoke('room_activity_command', { command });
  },

  // Soundboard
  soundboard: async (): Promise<SoundInfo[]> => {
    if (isTauri()) return invoke<SoundInfo[]>('soundboard');
    return [];
  },
  /** `wav` is a 16-bit mono 24 kHz WAV of at most 5 seconds. */
  uploadBoardSound: async (wav: Uint8Array, name: string, emoji?: string): Promise<SoundInfo> => {
    if (!isTauri()) throw new Error('The soundboard needs the desktop app');
    return invoke<SoundInfo>('upload_board_sound', { data: Array.from(wav), name, emoji: emoji?.trim() || null });
  },
  deleteBoardSound: async (soundId: string): Promise<void> => {
    if (isTauri()) return invoke('delete_board_sound', { soundId });
  },
  /** A sound's WAV bytes, or null when it is gone. */
  downloadBoardSound: async (soundId: string): Promise<ArrayBuffer | null> => {
    if (!isTauri()) return null;
    const bytes = await invoke<ArrayBuffer>('download_board_sound', { soundId });
    return bytes.byteLength > 0 ? bytes : null;
  },
  playBoardSound: async (soundId: string): Promise<void> => {
    if (isTauri()) return invoke('play_board_sound', { soundId });
  },
  musicSetVolume: async (volume: number): Promise<void> => {
    if (isTauri()) return invoke('music_set_volume', { volume });
  },

  // Event Listeners
  onSessionEvent: async <K extends keyof SessionEvents>(event: K, callback: (payload: SessionEvents[K]) => void): Promise<UnlistenFn> => {
    if (isTauri()) return listen<SessionEvents[K]>(event, ({ payload }) => callback(payload));
    return () => {};
  },
  onMusicEvent: async <K extends keyof MusicEvents>(event: K, callback: (payload: MusicEvents[K]) => void): Promise<UnlistenFn> => {
    if (isTauri()) return listen<MusicEvents[K]>(event, ({ payload }) => callback(payload));
    return () => {};
  },
  onNewMessage: async (cb: (msg: IncomingMessage) => void): Promise<UnlistenFn> => {
    if (isTauri()) {
      return listen<IncomingMessage>('new-message', (e) => cb(e.payload));
    }
    return () => {};
  },

  onUserSpeaking: async (cb: (data: { peer_id: number; is_speaking: boolean }) => void): Promise<UnlistenFn> => {
    if (isTauri()) {
      return listen('user-speaking', (e) => cb(e.payload as any));
    }
    return () => {};
  },

  onLocalSpeaking: async (cb: (isSpeaking: boolean) => void): Promise<UnlistenFn> => {
    if (isTauri()) {
      return listen('local-speaking', (e) => cb(e.payload as boolean));
    }
    return () => {};
  },

  onUserJoinedVoice: async (cb: (data: VoiceParticipant) => void): Promise<UnlistenFn> => {
    if (isTauri()) {
      return listen('user-joined-voice', (e) => cb(e.payload as VoiceParticipant));
    }
    return () => {};
  },

  onUserLeftVoice: async (cb: (data: { user_id: string; peer_id: number; channel_id: string }) => void): Promise<UnlistenFn> => {
    if (isTauri()) {
      return listen('user-left-voice', (e) => cb(e.payload as any));
    }
    return () => {};
  },

  onChannelCreated: async (cb: (channel: Channel) => void): Promise<UnlistenFn> => {
    if (isTauri()) {
      return listen('channel-created', (e) => cb((e.payload as { channel: Channel }).channel));
    }
    return () => {};
  },

  onTofuRequired: async (cb: (data: { hostname: string; fingerprint: string }) => void): Promise<UnlistenFn> => {
    if (isTauri()) {
      return listen('tofu-required', (e) => cb(e.payload as any));
    }
    return () => {};
  },

  onPingRtt: async (cb: (data: { rtt_ms: number }) => void): Promise<UnlistenFn> => {
    if (isTauri()) {
      return listen('ping-rtt', (e) => cb(e.payload as any));
    }
    return () => {};
  },
};
