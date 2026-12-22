import { beforeEach, expect, it, vi } from 'vitest';
import { t } from '../i18n';
import { api } from '../services/api';
import { appError, setAppError } from './notificationStore';
import { endedShare, screenAudioSource, isSharing, loadScreenSources, screenAudioKey, screenSources, sharingInfo, startSharing, stopSharing, stopWatching, watchShare, watching } from './screenStore';
import { shareStats } from './screenState';
import { sessionHandlers, resetSessionState } from './sessionStore';
import { allVoiceParticipants, setVoiceParticipants } from './voiceStore';
import { clearToasts, toasts } from '../ui/toastStore';

beforeEach(() => {
  vi.restoreAllMocks();
  resetSessionState();
  clearToasts();
  setAppError(null);
  setVoiceParticipants([
    { user_id: 'alice', peer_id: 20, username: 'alice', channel_id: 'room' },
    { user_id: 'bob', peer_id: 21, username: 'bob', channel_id: 'room' },
  ]);
});

it('AUD-018 lists the screens and windows that can be shared', async () => {
  const sources = { monitors: [{ id: 1, name: 'DISPLAY1', width: 1920, height: 1080, is_primary: true }],
    windows: [{ id: 9, title: 'Notes', app_name: 'notepad', width: 800, height: 600 }] };
  vi.spyOn(api, 'listScreenSources').mockResolvedValue(sources);
  await loadScreenSources();
  expect(screenSources()).toEqual(sources);
});

it('AUD-018 marks us as sharing only when the backend accepted the share', async () => {
  vi.spyOn(api, 'startScreenShare').mockRejectedValue('Could not capture the screen');
  expect(await startSharing('monitor', 1)).toContain('Could not capture');
  expect(isSharing()).toBe(false);

  vi.spyOn(api, 'startScreenShare').mockResolvedValue();
  expect(await startSharing('monitor', 1, true, 'DISPLAY1')).toBeNull();
  expect(isSharing()).toBe(true);
  expect(sharingInfo()).toEqual({ label: 'DISPLAY1', audio: true, fps: 30 });

  const stop = vi.spyOn(api, 'stopScreenShare').mockResolvedValue();
  await stopSharing();
  expect(isSharing()).toBe(false);
  expect(stop).toHaveBeenCalled();
});

it('AUD-018 a share that ends by itself is reported and clears the sharing state', async () => {
  vi.spyOn(api, 'startScreenShare').mockResolvedValue();
  await startSharing('window', 9);
  sessionHandlers['screen-share-ended']('window closed');
  expect(isSharing()).toBe(false);
  expect(appError()).toContain('window closed');
});

it('AUD-018 shows who is sharing, and stops watching when they stop', async () => {
  sessionHandlers['screen-share-started']({ user_id: 'alice', peer_id: 20, width: 1280, height: 720, fps: 30 });
  expect(allVoiceParticipants().find((p) => p.peer_id === 20)?.is_sharing).toBe(true);
  expect(allVoiceParticipants().find((p) => p.peer_id === 21)?.is_sharing).toBeFalsy();

  const subscribe = vi.spyOn(api, 'subscribeScreenShare').mockResolvedValue();
  await watchShare('alice', 20);
  expect(subscribe).toHaveBeenCalledWith('alice', 20, expect.objectContaining({ attemptId: expect.any(Number) }));
  expect(watching()).toEqual({ user_id: 'alice', peer_id: 20 });

  sessionHandlers['screen-share-stopped']({ peer_id: 20 });
  expect(allVoiceParticipants().find((p) => p.peer_id === 20)?.is_sharing).toBe(false);
  expect(watching()).toBeNull();
});

it.each(['stop', 'logout', 'leave'])('FS-044/046 %s invalidates an in-flight subscription', async action => {
  let resolve!: () => void;
  vi.spyOn(api, 'subscribeScreenShare').mockImplementation(() => new Promise<void>(done => { resolve = done; }));
  const ready = watchShare('alice', 20);
  if (action === 'stop') sessionHandlers['screen-share-stopped']({ peer_id: 20 });
  if (action === 'logout') resetSessionState();
  if (action === 'leave') sessionHandlers['user-left-voice']({ channel_id: 'room', peer_id: 20, user_id: 'alice' });
  resolve();
  await ready;
  expect(watching()).toBeNull();
});

it('FS-045 leaves no active viewer if the next subscription is refused', async () => {
  vi.spyOn(api, 'subscribeScreenShare').mockResolvedValueOnce().mockRejectedValueOnce('screen-share-unavailable');
  vi.spyOn(api, 'unsubscribeScreenShare').mockResolvedValue();
  await watchShare('alice', 20);
  await watchShare('bob', 21);
  expect(watching()).toBeNull();
  expect(appError()).toBeTruthy();
});

it('FS-044 delayed A cannot replace B after switching peers of the same user', async () => {
  let resolve!: () => void;
  vi.spyOn(api, 'subscribeScreenShare').mockImplementationOnce(() => new Promise<void>(done => { resolve = done; })).mockResolvedValue();
  vi.spyOn(api, 'unsubscribeScreenShare').mockResolvedValue();
  const old = watchShare('alice', 20);
  await watchShare('alice', 21);
  resolve();
  await old;
  expect(watching()).toEqual({ user_id: 'alice', peer_id: 21 });
});

it('AUD-018 watching another share first leaves the previous one', async () => {
  vi.spyOn(api, 'subscribeScreenShare').mockResolvedValue();
  const unsubscribe = vi.spyOn(api, 'unsubscribeScreenShare').mockResolvedValue();
  await watchShare('alice', 20);
  await watchShare('bob', 21);
  expect(unsubscribe).toHaveBeenCalledWith('alice', 20, expect.any(Number));
  expect(watching()?.peer_id).toBe(21);

  await stopWatching();
  expect(unsubscribe).toHaveBeenLastCalledWith('bob', 21, expect.any(Number));
  expect(watching()).toBeNull();
});

it('AUD-018 someone who leaves the room stops being watched', async () => {
  vi.spyOn(api, 'subscribeScreenShare').mockResolvedValue();
  await watchShare('alice', 20);
  sessionHandlers['user-left-voice']({ user_id: 'alice', peer_id: 20, channel_id: 'room' });
  expect(watching()).toBeNull();
});

it('AUD-018 losing the connection ends our share but keeps what we watch', async () => {
  vi.spyOn(api, 'startScreenShare').mockResolvedValue();
  vi.spyOn(api, 'subscribeScreenShare').mockResolvedValue();
  await startSharing('monitor', 1);
  await watchShare('alice', 20);
  sessionHandlers['connection-lost']('network down');
  expect(isSharing()).toBe(false);
  expect(watching()).toEqual({ user_id: 'alice', peer_id: 20 });
});

const snapshot = (voice_states: { user_id: string; peer_id: number; sharing_screen: boolean }[]) => ({
  user_id: 'me', session_peer_id: 10, channels: [], initial_state: { channels: [], online_users: [],
    voice_states: voice_states.map((state) => ({ ...state, username: state.user_id, channel_id: 'room', muted: false, deafened: false })) },
});

it('AUD-018 after a reconnect the watched share continues if its sharer is still sharing under the same peer id', async () => {
  const subscribe = vi.spyOn(api, 'subscribeScreenShare').mockResolvedValue();
  const unsubscribe = vi.spyOn(api, 'unsubscribeScreenShare').mockResolvedValue();
  await watchShare('alice', 20);
  sessionHandlers['connection-lost']('network down');
  sessionHandlers.authenticated(snapshot([{ user_id: 'alice', peer_id: 20, sharing_screen: true }]));
  sessionHandlers.reconnected(null);
  await Promise.resolve();
  expect(subscribe).toHaveBeenCalledTimes(2);
  expect(watching()).toEqual({ user_id: 'alice', peer_id: 20 });
  expect(unsubscribe).not.toHaveBeenCalled();
});

it('AUD-018 after a reconnect a sharer who came back under a new peer id ends the watch instead of being re-pointed', async () => {
  vi.spyOn(api, 'subscribeScreenShare').mockResolvedValue();
  const unsubscribe = vi.spyOn(api, 'unsubscribeScreenShare').mockResolvedValue();
  await watchShare('alice', 20);
  sessionHandlers['connection-lost']('network down');
  sessionHandlers.authenticated(snapshot([{ user_id: 'alice', peer_id: 33, sharing_screen: true }]));
  expect(watching()).toBeNull();
  expect(endedShare()).toMatchObject({ user_id: 'alice', peer_id: 20 });
  expect(unsubscribe).toHaveBeenCalledWith('alice', 20, expect.any(Number));
});

it('AUD-018 after a reconnect a share that ended meanwhile is closed, and the server stops forwarding it', async () => {
  vi.spyOn(api, 'subscribeScreenShare').mockResolvedValue();
  const unsubscribe = vi.spyOn(api, 'unsubscribeScreenShare').mockResolvedValue();
  await watchShare('alice', 20);
  sessionHandlers['connection-lost']('network down');
  sessionHandlers.authenticated(snapshot([{ user_id: 'alice', peer_id: 20, sharing_screen: false }]));
  expect(watching()).toBeNull();
  expect(unsubscribe).toHaveBeenCalledWith('alice', 20, expect.any(Number));
});

it('AUD-018 watching ends on both sides when the share ends, and a restarted share is not followed', async () => {
  const subscribe = vi.spyOn(api, 'subscribeScreenShare').mockResolvedValue();
  const unsubscribe = vi.spyOn(api, 'unsubscribeScreenShare').mockResolvedValue();
  sessionHandlers['screen-share-started']({ user_id: 'alice', peer_id: 20, width: 1280, height: 720, fps: 30 });
  await watchShare('alice', 20);
  sessionHandlers['screen-share-stopped']({ peer_id: 20 });
  expect(watching()).toBeNull();
  expect(endedShare()).toMatchObject({ user_id: 'alice', peer_id: 20 });
  expect(unsubscribe).toHaveBeenCalledWith('alice', 20, expect.any(Number));

  sessionHandlers['screen-share-started']({ user_id: 'alice', peer_id: 44, width: 1280, height: 720, fps: 30 });
  expect(watching()).toBeNull();
  expect(subscribe).toHaveBeenCalledTimes(1);
  expect(unsubscribe).toHaveBeenCalledTimes(1);
});

it('FS-033 keeps watching the selected device when another device of the same account starts sharing', async () => {
  vi.spyOn(api, 'subscribeScreenShare').mockResolvedValue();
  const unsubscribe = vi.spyOn(api, 'unsubscribeScreenShare').mockResolvedValue();
  await watchShare('alice', 20);
  sessionHandlers['screen-share-started']({ user_id: 'alice', peer_id: 44, width: 1280, height: 720, fps: 30 });
  expect(watching()).toEqual({ user_id: 'alice', peer_id: 20 });
  expect(unsubscribe).not.toHaveBeenCalled();
});

it('AUD-018 the snapshot tells a late joiner who is already sharing', () => {
  sessionHandlers.authenticated({ user_id: 'me', session_peer_id: 10, channels: [], initial_state: {
    channels: [], online_users: [],
    voice_states: [{ user_id: 'alice', peer_id: 20, username: 'alice', channel_id: 'room', muted: false, deafened: false, sharing_screen: true }],
  } });
  expect(allVoiceParticipants()[0].is_sharing).toBe(true);
});

it('FS-041 a late start A cannot overwrite or stop B', async () => {
  let resolve!: (generation: number) => void;
  const start = vi.spyOn(api, 'startScreenShare').mockResolvedValue(28)
    .mockImplementationOnce(() => new Promise<number>(done => { resolve = done; }));
  const cancel = vi.spyOn(api, 'cancelScreenShare').mockResolvedValue();
  const stop = vi.spyOn(api, 'stopScreenShare').mockResolvedValue();
  const old = startSharing('monitor', 1, false, 'A');
  await startSharing('monitor', 2, true, 'B');
  expect(cancel).toHaveBeenCalledExactlyOnceWith(start.mock.calls[0][6]);
  expect(start.mock.calls[1][6]).toBeGreaterThan(start.mock.calls[0][6]);
  resolve(27);
  await old;
  sessionHandlers['screen-audio-failed']({ generation: 27, reason: 'stale' });
  expect(sharingInfo()).toMatchObject({ label: 'B', audio: true });
  expect(appError()).toBeNull();
  expect(stop).not.toHaveBeenCalled();
});

it('FS-043 handles an early audio failure only for the generation that started', async () => {
  vi.spyOn(api, 'startScreenShare').mockResolvedValue(17);
  const ready = startSharing('monitor', 1, true);
  sessionHandlers['screen-audio-failed']({ generation: 17, reason: 'output lost' });
  sessionHandlers['screen-audio-failed']({ generation: 16, reason: 'stale' });
  await ready;
  expect(sharingInfo()?.audio).toBe(false);
  expect(appError()).toContain('output lost');
});

it('AUD-018 the screen sound is requested only when asked for, and failures are shown', async () => {
  const start = vi.spyOn(api, 'startScreenShare').mockResolvedValue(7);
  await startSharing('monitor', 1);
  expect(start).toHaveBeenLastCalledWith('monitor', 1, false, 'system', 30, undefined, expect.any(Number), null);
  await startSharing('monitor', 1, true);
  expect(start).toHaveBeenLastCalledWith('monitor', 1, true, 'system', 30, undefined, expect.any(Number), null);
  sessionHandlers['screen-audio-failed']({ generation: 7, reason: 'no output device' });
  expect(appError()).toContain('no output device');
});

it('AUD-018 the screen sound has its own volume key, apart from the voice', () => {
  expect(screenAudioKey(7)).toBe(7 + 0x40000000);
  expect(screenAudioKey(7)).not.toBe(7);
});

it('tracks the actual screen audio source and clears it when sharing ends', async () => {
  vi.spyOn(api, 'startScreenShare').mockResolvedValue(7);
  await startSharing('monitor', 1, true);
  sessionHandlers['screen-audio-source']({ generation: 7, source: 'device' });
  expect(screenAudioSource()).toBe('device');
  vi.spyOn(api, 'stopScreenShare').mockResolvedValue();
  await stopSharing();
  expect(screenAudioSource()).toBeNull();
  sessionHandlers['screen-audio-source']({ generation: 7, source: 'all-except-self' });
  expect(screenAudioSource()).toBeNull();
  sessionHandlers['screen-share-ended']('window closed');
  expect(screenAudioSource()).toBeNull();
});

it('explains a missing window without broadening the chosen audio scope', async () => {
  vi.spyOn(api, 'startScreenShare').mockResolvedValue(7);
  await startSharing('window', 1, true, 'Notes', 'window');
  sessionHandlers['screen-audio-failed']({ generation: 7, reason: 'window-audio-unavailable' });
  expect(appError()).toBe(t('Screen sound is not shared: the selected window is no longer available.'));
});
it('does not resurrect a share that ended while audio was starting', async () => {
  let complete!: () => void;
  vi.spyOn(api, 'startScreenShare').mockImplementation(() => new Promise<void>((resolve) => { complete = resolve; }));
  const pending = startSharing('window', 9, true, 'Notes', 'window');
  sessionHandlers['screen-share-ended']('window closed');
  complete();
  expect(await pending).toBe(t('Screen sharing stopped before it could start.'));
  expect(isSharing()).toBe(false);
  expect(sharingInfo()).toBeNull();
});

it('ignores a previous generation ending while a new share starts', async () => {
  vi.spyOn(api, 'startScreenShare').mockResolvedValue(10);
  await startSharing('window', 9, true, 'Old', 'window');
  vi.spyOn(api, 'stopScreenShare').mockResolvedValue();
  await stopSharing();
  let complete!: (generation: number) => void;
  vi.spyOn(api, 'startScreenShare').mockImplementation(() => new Promise<number>((resolve) => { complete = resolve; }));
  const pending = startSharing('window', 12, true, 'New', 'window');
  sessionHandlers['screen-share-ended']({ generation: 10, reason: 'old window closed' });
  complete(20);
  expect(await pending).toBeNull();
  expect(isSharing()).toBe(true);
  expect(sharingInfo()?.label).toBe('New');
  sessionHandlers['screen-share-ended']({ generation: 10, reason: 'old window closed' });
  expect(isSharing()).toBe(true);
  sessionHandlers['screen-share-ended']({ generation: 20, reason: 'new window closed' });
  expect(isSharing()).toBe(false);
});

it('remembers an end event received before the successful invoke reply', async () => {
  let complete!: (generation: number) => void;
  vi.spyOn(api, 'startScreenShare').mockImplementation(() => new Promise<number>((resolve) => { complete = resolve; }));
  const pending = startSharing('window', 9, true, 'Notes', 'window');
  sessionHandlers['screen-share-ended']({ generation: 30, reason: 'window closed' });
  complete(30);
  expect(await pending).toBe(t('Screen sharing stopped before it could start.'));
  expect(isSharing()).toBe(false);
  expect(sharingInfo()).toBeNull();
});

it('a room-changed end of an older share does not hide a share started during the switch', async () => {
  vi.spyOn(api, 'startScreenShare').mockResolvedValue(40);
  expect(await startSharing('window', 9, false, 'New room share', 'window')).toBeNull();
  sessionHandlers['screen-share-ended']({ generation: 39, reason: 'room-changed' });
  expect(isSharing()).toBe(true);
  expect(sharingInfo()?.label).toBe('New room share');
  expect(appError()).toBeNull();
});

it('a room-changed end of our current share stops it without an error message', async () => {
  vi.spyOn(api, 'startScreenShare').mockResolvedValue(41);
  await startSharing('window', 9, false, 'Notes', 'window');
  sessionHandlers['screen-share-ended']({ generation: 41, reason: 'room-changed' });
  expect(isSharing()).toBe(false);
  expect(sharingInfo()).toBeNull();
  expect(appError()).toBeNull();
});

it('a 60 FPS share that the computer cannot keep up with falls back to 30 and says so', async () => {
  const start = vi.spyOn(api, 'startScreenShare').mockResolvedValue(10);
  await startSharing('monitor', 1, false, 'DISPLAY1', 'system', 60);
  expect(start).toHaveBeenLastCalledWith('monitor', 1, false, 'system', 60, undefined, expect.any(Number), null);
  expect(sharingInfo()?.fps).toBe(60);
  sessionHandlers['screen-share-fps-fallback']({ generation: 10, fps: 30 });
  expect(sharingInfo()?.fps).toBe(30);
  expect(toasts().some((toast) => toast.title === t('Switched to 30 FPS'))).toBe(true);
  sessionHandlers['screen-share-fps-fallback']({ generation: 10, fps: 60 });
  expect(sharingInfo()?.fps).toBe(60);
});

it('the live statistics of our share are kept, and stopping the share clears them', async () => {
  vi.spyOn(api, 'startScreenShare').mockResolvedValue(10);
  await startSharing('monitor', 1, false, 'DISPLAY1', 'system', 60);
  sessionHandlers['screen-share-stats']({ generation: 10, captured_fps: 60, sent_fps: 58.4, encode_ms: 9, bitrate_kbps: 6900, target_fps: 60 });
  expect(shareStats()).toEqual({ captured_fps: 60, sent_fps: 58.4, encode_ms: 9, bitrate_kbps: 6900, target_fps: 60 });
  vi.spyOn(api, 'stopScreenShare').mockResolvedValue();
  await stopSharing();
  expect(shareStats()).toBeNull();

  vi.spyOn(api, 'startScreenShare').mockResolvedValue(20);
  await startSharing('monitor', 1, false, 'New display', 'system', 60);
  sessionHandlers['screen-share-stats']({ generation: 10, captured_fps: 60, sent_fps: 58.4, encode_ms: 9, bitrate_kbps: 6900, target_fps: 60 });
  sessionHandlers['screen-share-fps-fallback']({ generation: 10, fps: 30 });
  expect(shareStats()).toBeNull();
  expect(sharingInfo()?.fps).toBe(60);
  expect(toasts()).toHaveLength(0);
});
