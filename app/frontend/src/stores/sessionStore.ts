import { createSignal } from 'solid-js';
import { resetAdminState } from './adminStore';
import { invalidateSession, setNativeSessionGeneration } from './sessionOwner';
import { restoreGameActivities, setGameActivity } from './activityGameStore';
import type { DeviceSession, SessionEvents, SessionSnapshot, User, UserStatus } from '../types';
import { setPendingMismatch, setPendingTofu } from './tofuStore';
import { receiveInviteLink, setPendingInvite } from './inviteLink';
import { activeChannel, applyChannelSnapshot, channels, handleChannelCreated, handleChannelDeleted, handleChannelUpdated, handleIncomingMessage, handleMessageRejected, interruptDeliveries, selectChannel } from './chatStore';
import { activeVoiceChannel, allVoiceParticipants, handlePushToTalk, toggleMute, handleHotkey, handleMicLevel, handleMicTest, handleVoiceQuality, handleUserSpeaking, joinVoice, leaveVoice, joiningVoiceChannelId, setJoiningVoiceChannelId, resetMicPreview, setActiveVoiceChannel, setIsMuted, setIsDeafened, setIsLocalSpeaking, setPingRtt, setSpeakingPeers, setVoiceParticipants } from './voiceStore';
import { setAppError } from './notificationStore';
import { t } from '../i18n';
import { classifyEnd, sessionEnded, setSessionEnded } from './sessionEnd';
import { reactToFlockCall, reactToMessage, reactToMissedRing, reactToRing, reactToShareStarted, reactToVoiceMovement } from './desktop';
import { clearJoinSounds, invalidateJoinSound } from './joinSound';
import { clearTyping, isMentioned, noteIncoming, noteTyping, resetActivity, setUnreadFromServer } from './activityStore';
import { handleMessageDeleted, handleMessageEdited, handleReactionChanged, renameAuthor } from './chatStore';
import { currentUser, setCurrentUser } from './authStore';
import { resetScreenState, resetScreenStateOnDisconnect, setWatching, viewerTarget, watching } from './screenState';
import { endWatching, lastShareStartedAt, resumeWatching, screenHandlers, stopSharing } from './screenStore';
import { describeError } from '../i18n/errors';
import { applySavedVolume } from './volumeStore';
import { pushToast } from '../ui/toastStore';
import { updateVoiceLevels } from './levelStore';
import { handleFlockRefusal, receiveFlockCall } from './flockStore';
import { handleSoundPlayed } from './soundboardStore';
import { receiveRing, resetRings, ringChanged } from './ringStore';
import { applyRoomActivity, resetRoomActivity } from './roomActivityStore';
export { appError, setAppError } from './notificationStore';

export const [connectionStatus, setConnectionStatus] = createSignal<'connected' | 'disconnected' | 'reconnecting' | 'failed'>('disconnected');
export const [connectionError, setConnectionError] = createSignal<string | null>(null);
/** Failed reconnect tries so far and the wait before the next one. */
export const [reconnectInfo, setReconnectInfo] = createSignal<{ attempt: number; retryInSecs: number } | null>(null);
export const [localPeerId, setLocalPeerId] = createSignal<number | null>(null);
export { nativeSessionGeneration, setNativeSessionGeneration, currentSessionGeneration, sessionGuard } from './sessionOwner';
export const [sessionUserId, setSessionUserId] = createSignal<string | null>(null);
export const [knownUsers, setKnownUsers] = createSignal<User[]>([]);
export const [presence, setPresence] = createSignal<Record<string, UserStatus>>({});
/** What people wrote next to their status. */
export const [statusTexts, setStatusTexts] = createSignal<Record<string, string>>({});
export const [serverFeatures, setServerFeatures] = createSignal<string[]>([]);
export const onlineUsers = () => knownUsers().filter((user) => (presence()[user.id] ?? user.status) !== 'offline');
/**
 * My own status. The presence map wins: the server's self presence-update can arrive before the
 * user record is set, and the user record has no status field from the server at sign-in.
 */
export function myStatus(): UserStatus {
  const me = currentUser();
  if (!me) return 'online';
  return presence()[me.id] ?? me.status ?? 'online';
}
/** Signed-in devices of the current account; cleared with the rest of the session on sign-out. */
export const [sessions, setSessions] = createSignal<DeviceSession[]>([]);

export function resetSessionState() {
  invalidateSession();
  setActiveVoiceChannel(null);
  setJoiningVoiceChannelId(null);
  updateVoiceLevels({ levels: [] });
  restoreGameActivities();
  setServerFeatures([]);
  clearJoinSounds();
  resetMicPreview();
  setSessions([]);
  setConnectionStatus('disconnected');
  setConnectionError(null);
  setReconnectInfo(null);
  setLocalPeerId(null);
  setSessionUserId(null);
  setKnownUsers([]);
  setPresence({});
  setStatusTexts({});
  setVoiceParticipants([]);
  setSpeakingPeers(new Set<number>());
  setIsLocalSpeaking(false);
  setPingRtt(null);
  resetScreenState();
  resetRings();
  resetRoomActivity();
  resetActivity();
  resetAdminState();
  setAppError(null);
}

/** A refused share was started just now: the server never had it, so only our share is stopped. */
const SHARE_REFUSAL_WINDOW_MS = 3000;

/** The server limits joins and shares. Each refusal names its action, so each one undoes only its own local state. */
function handleVoiceRefusal(error: { code: number; message: string }): boolean {
  if (error.code !== 429) return false;
  const join = /^Wait \d+ s; too many room joins/.test(error.message);
  const share = /^Wait \d+ s; too many screen shares/.test(error.message);
  if (!join && !share) return false;
  setAppError(describeError(`${error.code}: ${error.message}`));
  if (share && Date.now() - lastShareStartedAt() < SHARE_REFUSAL_WINDOW_MS) void stopSharing();
  return true;
}

export const sessionHandlers: { [K in keyof SessionEvents]: (payload: SessionEvents[K]) => void } = {
  authenticated: (data) => {
    const { online_users, offline_users = [] } = data.initial_state;
    setNativeSessionGeneration(data.session_generation ?? null);
    restoreGameActivities(data.initial_state.features?.includes('activity') ? data.initial_state.activities : []);
    setServerFeatures(data.initial_state.features ?? []);
    setSessionUserId(data.user_id);
    setLocalPeerId(data.session_peer_id);
    applyChannelSnapshot(data.initial_state.channels);
    const joined = activeVoiceChannel();
    if (joined) setActiveVoiceChannel(data.voice_uuid === null ? null : data.initial_state.channels.find(c =>
      c.id === joined.id && c.short_id === joined.short_id && c.channel_type === 'voice') ?? null);
    setKnownUsers([...online_users, ...offline_users]);
    const account = currentUser();
    const actual = online_users.find(user => user.id === data.user_id);
    if (account && actual && account.id === actual.id && account.role !== actual.role) {
      resetAdminState();
      setCurrentUser({ ...account, role: actual.role });
    }
    setPresence(Object.fromEntries([
      ...online_users.map((user) => [user.id, user.status ?? 'online'] as const),
      ...offline_users.map((user) => [user.id, 'offline'] as const),
    ]));
    setStatusTexts(Object.fromEntries(online_users.flatMap((user) => (user.status_text ? [[user.id, user.status_text]] : []))));
    setVoiceParticipants(data.initial_state.voice_states.map(({ muted, deafened, sharing_screen, ...participant }) => ({
      ...participant, is_muted: muted, is_deafened: deafened, is_sharing: sharing_screen,
    })));
    setConnectionStatus('connected');
    setConnectionError(null);
    setReconnectInfo(null);
    setUnreadFromServer(data.initial_state.unread);
    for (const state of data.initial_state.voice_states) void applySavedVolume(state.user_id, state.peer_id);
    const watched = watching();
    if (watched) {
      const sharer = data.initial_state.voice_states.find((state) => state.user_id === watched.user_id && state.peer_id === watched.peer_id && state.sharing_screen);
      // The share ended, or came back under another peer id, while we were away: watching ends, as it does live.
      if (!sharer || sharer.peer_id !== watched.peer_id) endWatching(watched, undefined);
    }
  },
  'new-message': (incoming) => {
    handleIncomingMessage(incoming);
    clearTyping(incoming.channel_id, incoming.author_id);
    noteIncoming(incoming);
    reactToMessage(incoming, isMentioned(incoming));
  },
  'activity-changed': setGameActivity,
  // A lambda, not the function itself: flockStore may still be loading when this table is built.
  // The caller's name as this person knows it; the server's name is the fallback.
  'flock-call': (call) => {
    const from_name = knownUsers().find((user) => user.id === call.from_user_id)?.display_name || call.from_name;
    const named = { ...call, from_name };
    receiveFlockCall(named);
    reactToFlockCall(named);
  },
  'incoming-ring': (ring) => {
    const from_name = knownUsers().find((user) => user.id === ring.from_user_id)?.display_name || ring.from_name;
    const named = { ...ring, from_name };
    receiveRing(named);
    reactToRing(named);
  },
  'ring-changed': (change) => {
    const missed = ringChanged(change);
    if (missed) reactToMissedRing(missed);
  },
  'room-activity': (event) => applyRoomActivity(event),
  'sound-played': (event) => handleSoundPlayed(event),
  'message-edited': handleMessageEdited,
  'message-deleted': handleMessageDeleted,
  'reaction-changed': handleReactionChanged,
  'user-typing': (event) => noteTyping(event),
  'role-changed': ({ user_id, role }) => {
    setKnownUsers(users => users.map(user => user.id === user_id ? { ...user, role } : user));
    const me = currentUser();
    if (me?.id === user_id) {
      resetAdminState();
      setCurrentUser({ ...me, role });
    }
  },
  'user-profile-changed': ({ user_id, display_name }) => {
    setKnownUsers((previous) => previous.map((user) => (user.id === user_id ? { ...user, display_name } : user)));
    setVoiceParticipants((previous) => previous.map((p) => (p.user_id === user_id ? { ...p, username: display_name } : p)));
    renameAuthor(user_id, display_name);
    const me = currentUser();
    if (me && me.id === user_id) setCurrentUser({ ...me, display_name });
  },
  'message-rejected': handleMessageRejected,
  'user-speaking': (data) => handleUserSpeaking(data.peer_id, data.is_speaking),
  'local-speaking': setIsLocalSpeaking,
  'ping-rtt': (data) => setPingRtt(data.rtt_ms),
  'mic-level': handleMicLevel,
  'voice-levels': updateVoiceLevels,
  'mic-test': handleMicTest,
  hotkey: (action) => void handleHotkey(action),
  'voice-quality': handleVoiceQuality,
  'tofu-required': setPendingTofu,
  'tofu-mismatch': setPendingMismatch,
  'invite-link': (url) => { receiveInviteLink(url); },
  'reconnect-attempt': ({ attempt, retry_in_secs }) => setReconnectInfo({ attempt, retryInSecs: retry_in_secs }),
  'channel-created': ({ channel }) => handleChannelCreated(channel),
  'channel-updated': ({ channel }) => {
    handleChannelUpdated(channel);
    if (activeVoiceChannel()?.id === channel.id) setActiveVoiceChannel(channel);
  },
  'channel-deleted': ({ channel_id }) => {
    handleChannelDeleted(channel_id);
    if (activeVoiceChannel()?.id === channel_id) void leaveVoice();
  },
  'user-joined-voice': (data) => {
    setVoiceParticipants((previous) => [
      ...previous.filter((participant) => participant.peer_id !== data.peer_id), data,
    ]);
    void applySavedVolume(data.user_id, data.peer_id);
    if (activeVoiceChannel()?.id === data.channel_id) reactToVoiceMovement('join', data.username, data.user_id);
  },
  'user-left-voice': (data) => {
    // Decide from the event's room and read the name before the participant is removed.
    const inMyRoom = activeVoiceChannel()?.id === data.channel_id;
    const name = allVoiceParticipants().find((participant) => participant.peer_id === data.peer_id)?.username ?? '';
    // Say why the watched share ended while the sharer's name is still known.
    if (viewerTarget()?.peer_id === data.peer_id) screenHandlers['screen-share-stopped']({ peer_id: data.peer_id, reason: 'Left' });
    setVoiceParticipants((previous) => previous.filter((participant) => participant.peer_id !== data.peer_id || participant.channel_id !== data.channel_id));
    handleUserSpeaking(data.peer_id, false);
    if (inMyRoom) reactToVoiceMovement('leave', name, data.user_id);
  },
  'user-voice-state-changed': (data) => setVoiceParticipants((previous) => previous.map((participant) =>
    participant.peer_id === data.peer_id ? { ...participant, is_muted: data.muted, is_deafened: data.deafened } : participant)),
  ...screenHandlers,
  'screen-share-started': (data) => {
    screenHandlers['screen-share-started'](data);
    reactToShareStarted(data.user_id);
  },
  'presence-update': (data) => {
    setPresence((previous) => ({ ...previous, [data.user_id]: data.status }));
    setStatusTexts((previous) => {
      const { [data.user_id]: _old, ...rest } = previous;
      return data.status_text && data.status !== 'offline' ? { ...rest, [data.user_id]: data.status_text } : rest;
    });
    const me = currentUser();
    if (me && me.id === data.user_id) setCurrentUser({ ...me, status: data.status, status_text: data.status_text ?? null });
  },
  'tray-toggle-mute': () => { void toggleMute(); },
  'push-to-talk': ({ pressed }) => handlePushToTalk(pressed),
  'server-mute-changed': ({ peer_id, server_muted }) => setVoiceParticipants((previous) => previous.map((participant) =>
    participant.peer_id === peer_id ? { ...participant, server_muted } : participant)),
  'voice-kicked': ({ channel_id }) => {
    if (activeVoiceChannel()?.id !== channel_id && joiningVoiceChannelId() !== channel_id) return;
    void leaveVoice();
    pushToast({ kind: 'warn', title: t('You were removed from the voice room'), text: t('A moderator sent you out. You can join again.') });
  },
  'voice-moved': ({ channel_id }) => {
    const room = channels().find((channel) => channel.id === channel_id && channel.channel_type === 'voice');
    if (!room) return;
    void joinVoice(room);
    pushToast({ kind: 'info', title: t('A moderator moved you to {room}', { room: room.name }) });
  },
  'avatar-changed': ({ user_id, avatar_url }) => {
    setKnownUsers((previous) => previous.map((user) => (user.id === user_id ? { ...user, avatar_url } : user)));
    const me = currentUser();
    if (me && me.id === user_id) setCurrentUser({ ...me, avatar_url });
  },
  'join-sound-changed': ({ user_id }) => invalidateJoinSound(user_id),
  'connection-lost': (reason) => {
    resetRings();
    interruptDeliveries();
    restoreGameActivities();
    setServerFeatures([]);
    resetMicPreview();
    const ended = classifyEnd(reason);
    if (ended) {
      setSessionEnded(ended);
      setPendingInvite(null);
    }
    setConnectionStatus('disconnected');
    setConnectionError(reason);
    setVoiceParticipants([]);
    setSpeakingPeers(new Set<number>());
    setIsLocalSpeaking(false);
    setPingRtt(null);
    resetScreenStateOnDisconnect();
  },
  reconnecting: () => setConnectionStatus('reconnecting'),
  reconnected: () => {
    interruptDeliveries();
    clearJoinSounds();
    void resumeWatching();
    setConnectionStatus('connected'); setConnectionError(null); setReconnectInfo(null);
    const channel = activeChannel();
    if (channel?.channel_type === 'text') void selectChannel(channel, true);
  },
  'reconnect-failed': (reason) => {
    restoreGameActivities();
    setServerFeatures([]);
    setConnectionStatus('failed');
    setConnectionError(reason);
    // Keep the more specific reason we may already have (banned, kicked).
    const ended = classifyEnd(reason);
    if (ended && !sessionEnded()) setSessionEnded(ended);
  },
  'server-error': (error) => {
    if (handleVoiceRefusal(error)) return;
    if (!handleFlockRefusal(error)) setAppError(describeError(`${error.code}: ${error.message}`));
  },
  'audio-device-lost': () => {
    resetMicPreview();
    setAppError(t('An audio device was disconnected; reopening the audio devices...'));
  },
  'audio-processing-failed': ({ message }) => {
    resetMicPreview();
    setIsLocalSpeaking(false);
    handleMicTest({ phase: 'done' });
    handleMicLevel({ db: -120 });
    setAppError(t('Voice processing stopped: {message}. Rejoin the voice channel to retry.', { message }));
  },
  'audio-device-failed': () => {
    resetMicPreview();
    setAppError(t('The audio devices keep failing. Check them, then rejoin the voice channel.'));
  },
  'audio-device-fallback': ({ kind, wanted }) =>
    setAppError(t('"{wanted}" is not available; using the system default {kind} device instead.', { wanted, kind: t(kind) })),
};

export function appendMissingProfiles({ online_users, offline_users = [] }: SessionEvents['authenticated']['initial_state']) {
  setKnownUsers((previous) => {
    const knownIds = new Set(previous.map((user) => user.id));
    const added: User[] = [];
    for (const user of [...online_users, ...offline_users]) {
      if (knownIds.has(user.id)) continue;
      knownIds.add(user.id);
      added.push(user);
    }
    return added.length ? [...previous, ...added] : previous;
  });
}

export function restoreSessionSnapshot(snapshot: SessionSnapshot) {
  if (snapshot.connected && snapshot.initial_state) {
    sessionHandlers.authenticated({ user_id: snapshot.user_id, session_peer_id: snapshot.session_peer_id, session_generation: snapshot.session_generation,
      channels: snapshot.initial_state.channels, initial_state: snapshot.initial_state });
  } else {
    restoreGameActivities();
    setServerFeatures([]);
    resetMicPreview();
    setConnectionStatus('disconnected');
  }
  setIsMuted(snapshot.muted);
  setIsDeafened(snapshot.deafened);
  setActiveVoiceChannel(channels().find((channel) => channel.channel_type === 'voice' &&
    channel.short_id === snapshot.current_voice_channel) ?? null);
  setPendingTofu(snapshot.pending_tofu);
}
