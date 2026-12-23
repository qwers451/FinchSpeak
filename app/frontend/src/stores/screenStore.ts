import { api } from '../services/api';
import type { SessionEvents, ShareAudioScope, ShareBitrate } from '../types';
import { announcedShares, beginWatch, currentWatchAttempt, pendingScreenStart, setPendingScreenStart, setViewerStats, viewerTarget } from './screenState';
import { nativeSessionGeneration, sessionGuard } from './sessionOwner';
import { setAppError } from './notificationStore';
import { t } from '../i18n';
import { screenShareGeneration, setScreenShareGeneration, lastEndedScreenShareGeneration, setLastEndedScreenShareGeneration, endLocalScreenShare, screenShareEpoch, setScreenAudioSource, endedShare, isSharing, resetScreenState, setEndedShare, setIsSharing, setSoundExclusionFailed, setStoppingShare, stoppingShare, setScreenSources, setSharingInfo, setShareStats, setWatching, sharingInfo, watching } from './screenState';
import { pushToast } from '../ui/toastStore';
import { allVoiceParticipants, setVoiceParticipants } from './voiceStore';
import { endReasonFromServer } from '../components/screen/viewerState';
import { describeError } from '../i18n/errors';

export { screenAudioSource, setScreenAudioSource, endedShare, isSharing, screenSources, sharingInfo, watching } from './screenState';

export { screenAudioKey } from './volumeStore';

let sourceRequest = 0;
export async function loadScreenSources() {
  const request = ++sourceRequest;
  const current = sessionGuard();
  try {
    const sources = await api.listScreenSources();
    if (request === sourceRequest && current()) setScreenSources(sources);
  } catch (err) {
    if (request !== sourceRequest || !current()) return;
    setScreenSources({ monitors: [], windows: [] });
    setAppError(describeError(err));
  }
}

// A reloaded webview can talk to the same native process.
let nextAttempt = Date.now() * 1000;
type AudioEvent = SessionEvents['screen-audio-failed'] | SessionEvents['screen-audio-source'];
const earlyAudio = new Map<number, AudioEvent>();
function applyAudio(event: AudioEvent) {
  if ('source' in event) {
    if (sharingInfo()?.audio) setScreenAudioSource(event.source);
    return;
  }
  setScreenAudioSource(null);
  setSharingInfo(info => info && { ...info, audio: false });
  if (event.reason === 'sound-exclusion-unavailable') setSoundExclusionFailed(true);
  setAppError(({
    'window-audio-unavailable': t('Screen sound is not shared: the selected window is no longer available.'),
    'sound-exclusion-unavailable': t('Screen sound is not shared: Windows could not leave FinchSpeak out of it. The picture goes on.'),
    'sound-source-lost': t('Screen sound has stopped: its source was disconnected. The picture goes on.'),
  } as Record<string, string>)[event.reason] ?? t('Screen sound is not shared: {reason}', { reason: event.reason }));
}

function receiveAudio(event: AudioEvent) {
  if (event.generation === screenShareGeneration()) applyAudio(event);
  else if (pendingScreenStart) {
    const previous = earlyAudio.get(event.generation);
    if (!previous || !('reason' in previous)) earlyAudio.set(event.generation, event);
  }
}

/** Start sharing; returns the reason when it did not work (the picker shows it), else `null`. */
export async function startSharing(kind: 'monitor' | 'window' | 'game', id: number, withAudio = false, label = '', audioScope: ShareAudioScope = 'system', fps: 30 | 60 = 30, bitrateKbps?: ShareBitrate, controller = new AbortController(), pid?: number): Promise<string | null> {
  pendingScreenStart?.abort();
  const attempt = ++nextAttempt;
  const epoch = screenShareEpoch();
  const current = sessionGuard();
  const stopped = t('Screen sharing stopped before it could start.');
  if (controller.signal.aborted) return stopped;
  setPendingScreenStart(controller);
  earlyAudio.clear();
  const cancel = () => {
    if (pendingScreenStart === controller) setPendingScreenStart(null);
    void api.cancelScreenShare(attempt).catch(err => {
      if (current() && attempt === nextAttempt) setAppError(describeError(err));
    });
  };
  controller.signal.addEventListener('abort', cancel, { once: true });
  setScreenAudioSource(null);
  try {
    const generation = await api.startScreenShare(kind, id, withAudio, audioScope, fps, bitrateKbps, attempt, nativeSessionGeneration(), pid);
    if (pendingScreenStart !== controller || !current() || screenShareEpoch() !== epoch || (typeof generation === 'number' && generation <= lastEndedScreenShareGeneration())) {
      controller.abort();
      return stopped;
    }
    const audio = typeof generation === 'number' && earlyAudio.get(generation);
    setScreenShareGeneration(typeof generation === 'number' ? generation : null);
    setIsSharing(true);
    setSharingInfo({ label, audio: withAudio && !(audio && 'reason' in audio), fps });
    if (audio) applyAudio(audio);
    return null;
  } catch (err) {
    if (pendingScreenStart !== controller || !current()) return stopped;
    const reason = String(err).replace(/^Error:\s*/, '');
    return reason === 'screen-share-ended-before-start' ? stopped : reason;
  } finally {
    controller.signal.removeEventListener('abort', cancel);
    if (pendingScreenStart === controller) setPendingScreenStart(null);
    if (attempt === nextAttempt) earlyAudio.clear();
  }
}

/** Stop our share. It counts as running until the native side confirms: until then something may still be sent. */
export async function stopSharing() {
  if (!isSharing()) {
    endLocalScreenShare();
    await api.stopScreenShare().catch(err => setAppError(describeError(err)));
    return;
  }
  if (stoppingShare()) return;
  setStoppingShare(true);
  const generation = screenShareGeneration();
  try {
    await api.stopScreenShare();
    // It may have ended by itself meanwhile, and another one may have started.
    if (screenShareGeneration() === generation) endLocalScreenShare();
  } catch (err) {
    setAppError(t('Could not stop sharing: {error}', { error: describeError(err) }));
  } finally {
    setStoppingShare(false);
  }
}

/** The server refused our share, now or before the start command returned. Nobody ever saw it. */
export function dropRefusedShare() {
  endLocalScreenShare();
  void api.stopScreenShare().catch(err => setAppError(describeError(err)));
}

/** Start watching someone's screen. Only one share is watched at a time. */
export async function watchShare(userId: string, peerId: number) {
  const previous = viewerTarget();
  if (previous?.peer_id === peerId && previous.user_id === userId) return;
  const oldAttempt = currentWatchAttempt();
  const current = sessionGuard();
  const target = { user_id: userId, peer_id: peerId };
  setEndedShare(null);
  const pending = beginWatch(target);
  const valid = () => current() && currentWatchAttempt() === pending.attemptId;
  const request = { ...pending, expectedSession: nativeSessionGeneration(), valid };
  try {
    if (previous) await api.unsubscribeScreenShare(previous.user_id, previous.peer_id, oldAttempt);
    if (!valid()) return;
    await api.subscribeScreenShare(userId, peerId, request);
    if (valid()) setWatching(target);
  } catch (err) {
    if (!valid()) return;
    setWatching(null);
    const error = String(err);
    if (error.includes('screen-decoder-unavailable')) setAppError(t('This computer cannot play the video'));
    else if (error.includes('screen-peer-unavailable')) setAppError(t('This server cannot confirm which device is sharing. Update the server to watch.'));
    else setAppError(t('Could not confirm this screen share. Choose a live stream and try again.'));
  }
}

export async function resumeWatching() {
  const previous = watching();
  if (!previous) return;
  setWatching(null);
  await watchShare(previous.user_id, previous.peer_id);
}

export async function stopWatching() {
  const current = viewerTarget();
  const attempt = currentWatchAttempt();
  const valid = sessionGuard();
  setWatching(null);
  if (!current) return;
  try {
    await api.unsubscribeScreenShare(current.user_id, current.peer_id, attempt);
  } catch (err) {
    if (valid() && currentWatchAttempt() === attempt + 1) setAppError(describeError(err));
  }
}

/** Close the "sharer stopped" screen and go back to the room. */
export function closeEndedShare() {
  setEndedShare(null);
}

/** The share we watch is over: say so, and tell the server to stop forwarding it to us. */
export function endWatching(watched: { user_id: string; peer_id: number }, reason: string | undefined) {
  const attempt = currentWatchAttempt();
  const name = allVoiceParticipants().find((participant) => participant.peer_id === watched.peer_id)?.username ?? t('The sharer');
  setEndedShare({ user_id: watched.user_id, peer_id: watched.peer_id, name, reason: endReasonFromServer(reason) });
  setWatching(null);
  // Best effort: the backend has already stopped watching; this only stops the server's forwarding.
  api.unsubscribeScreenShare(watched.user_id, watched.peer_id, attempt).catch(() => undefined);
}

function noteEnded(peerId: number, reason: string | undefined) {
  const watched = viewerTarget();
  if (!watched || watched.peer_id !== peerId) return;
  endWatching(watched, reason);
}

const markSharing = (peerId: number, sharing: boolean) =>
  setVoiceParticipants((previous) => previous.map((participant) =>
    participant.peer_id === peerId ? { ...participant, is_sharing: sharing } : participant));

function showFpsFallback(fps: number) {
  const info = sharingInfo();
  if (!info || (fps !== 30 && fps !== 60) || info.fps === fps) return;
  setSharingInfo({ ...info, fps });
  if (fps === 60) return;
  pushToast({ kind: 'warn', title: t('Switched to 30 FPS'), text: t('This computer cannot encode 60 frames per second in time.') });
}

export const screenHandlers: Pick<{ [K in keyof SessionEvents]: (payload: SessionEvents[K]) => void },
  'screen-share-state' | 'screen-viewer-stuck' | 'screen-share-started' | 'screen-share-stopped' | 'screen-share-ended' | 'screen-audio-failed' | 'screen-audio-source' | 'screen-share-stats' | 'screen-share-fps-fallback' | 'screen-viewer-stats'> = {
  'screen-viewer-stats': (stats) => {
    if (stats.peer_id === watching()?.peer_id) setViewerStats(stats);
  },
  'screen-share-started': (data) => {
    announcedShares.add(data.peer_id);
    markSharing(data.peer_id, true);
  },
  'screen-share-state': (data) => {
    if (!announcedShares.has(data.peer_id)) markSharing(data.peer_id, data.sharing);
  },
  'screen-viewer-stuck': (data) => {
    if (watching()?.peer_id === data.peer_id) void resumeWatching();
  },
  'screen-share-stopped': (data) => {
    announcedShares.add(data.peer_id);
    noteEnded(data.peer_id, data.reason);
    markSharing(data.peer_id, false);
  },
  'screen-audio-source': receiveAudio,
  'screen-share-stats': ({ generation, ...stats }) => {
    if (generation !== screenShareGeneration()) return;
    setShareStats(stats);
    // The fallback event can arrive before a slow start command has returned its generation.
    showFpsFallback(stats.target_fps);
  },
  'screen-share-fps-fallback': ({ generation, fps }) => {
    if (generation === screenShareGeneration()) showFpsFallback(fps);
  },
  'screen-audio-failed': receiveAudio,
  'screen-share-ended': (data) => {
    if (typeof data !== 'string') {
      setLastEndedScreenShareGeneration((previous) => Math.max(previous, data.generation));
      if (screenShareGeneration() !== data.generation) return;
    }
    const reason = typeof data === 'string' ? data : data.reason;
    endLocalScreenShare();
    // A room switch ends our share on purpose: the user did not lose it to an error.
    // The server's refusal has its own message.
    if (reason !== 'room-changed' && reason !== 'refused') setAppError(t('Screen sharing stopped: {reason}', { reason }));
  },
};

export { resetScreenState, isSharing as isSharingScreen, endedShare as endedShareSignal };
