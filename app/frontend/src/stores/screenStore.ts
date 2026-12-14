import { api } from '../services/api';
import type { SessionEvents, ShareBitrate } from '../types';
import { pendingScreenStart, setPendingScreenStart, setViewerStats } from './screenState';
import { nativeSessionGeneration, sessionGuard } from './sessionOwner';
import { setAppError } from './notificationStore';
import { t } from '../i18n';
import { screenShareGeneration, setScreenShareGeneration, lastEndedScreenShareGeneration, setLastEndedScreenShareGeneration, endLocalScreenShare, screenShareEpoch, setScreenAudioSource, endedShare, isSharing, resetScreenState, setEndedShare, setIsSharing, setScreenSources, setSharingInfo, setShareStats, setWatching, sharingInfo, watching } from './screenState';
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

let shareStartedAt = 0;

/** When the last share was started (ms since epoch). A refusal right after it means the share did not stand. */
export function lastShareStartedAt(): number {
  return shareStartedAt;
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
  setAppError(event.reason === 'window-audio-unavailable'
    ? t('Screen sound is not shared: the selected window is no longer available.')
    : t('Screen sound is not shared: {reason}', { reason: event.reason }));
}

function receiveAudio(event: AudioEvent) {
  if (event.generation === screenShareGeneration()) applyAudio(event);
  else if (pendingScreenStart) {
    const previous = earlyAudio.get(event.generation);
    if (!previous || !('reason' in previous)) earlyAudio.set(event.generation, event);
  }
}

/** Start sharing; returns the reason when it did not work (the picker shows it), else `null`. */
export async function startSharing(kind: 'monitor' | 'window', id: number, withAudio = false, label = '', audioScope: 'system' | 'window' = 'system', fps: 30 | 60 = 30, bitrateKbps?: ShareBitrate, controller = new AbortController()): Promise<string | null> {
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
    const generation = await api.startScreenShare(kind, id, withAudio, audioScope, fps, bitrateKbps, attempt, nativeSessionGeneration());
    if (pendingScreenStart !== controller || !current() || screenShareEpoch() !== epoch || (typeof generation === 'number' && generation <= lastEndedScreenShareGeneration())) {
      controller.abort();
      return stopped;
    }
    const audio = typeof generation === 'number' && earlyAudio.get(generation);
    setScreenShareGeneration(typeof generation === 'number' ? generation : null);
    setIsSharing(true);
    setSharingInfo({ label, audio: withAudio && !(audio && 'reason' in audio), fps });
    if (audio) applyAudio(audio);
    shareStartedAt = Date.now();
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

export async function stopSharing() {
  endLocalScreenShare();
  try {
    await api.stopScreenShare();
  } catch (err) {
    setAppError(describeError(err));
  }
}

/** Start watching someone's screen. Only one share is watched at a time. */
export async function watchShare(userId: string, peerId: number) {
  const previous = watching();
  setEndedShare(null);
  try {
    if (previous && previous.user_id !== userId) await api.unsubscribeScreenShare(previous.user_id);
    await api.subscribeScreenShare(userId, peerId);
    setWatching({ user_id: userId, peer_id: peerId });
  } catch (err) {
    setAppError(describeError(err));
  }
}

export async function stopWatching() {
  const current = watching();
  setWatching(null);
  if (!current) return;
  try {
    await api.unsubscribeScreenShare(current.user_id);
  } catch (err) {
    setAppError(describeError(err));
  }
}

/** Close the "sharer stopped" screen and go back to the room. */
export function closeEndedShare() {
  setEndedShare(null);
}

/** The share we watch is over: say so, and tell the server to stop forwarding it to us. */
export function endWatching(watched: { user_id: string; peer_id: number }, reason: string | undefined) {
  const name = allVoiceParticipants().find((participant) => participant.peer_id === watched.peer_id)?.username ?? t('The sharer');
  setEndedShare({ user_id: watched.user_id, peer_id: watched.peer_id, name, reason: endReasonFromServer(reason) });
  setWatching(null);
  // Best effort: the backend has already stopped watching; this only stops the server's forwarding.
  api.unsubscribeScreenShare(watched.user_id).catch(() => undefined);
}

function noteEnded(peerId: number, reason: string | undefined) {
  const watched = watching();
  if (!watched || watched.peer_id !== peerId) return;
  endWatching(watched, reason);
}

const markSharing = (peerId: number, sharing: boolean) =>
  setVoiceParticipants((previous) => previous.map((participant) =>
    participant.peer_id === peerId ? { ...participant, is_sharing: sharing } : participant));

function showFpsFallback(fps: number) {
  const info = sharingInfo();
  if (fps !== 30 || info?.fps !== 60) return;
  setSharingInfo({ ...info, fps });
  pushToast({ kind: 'warn', title: t('Switched to 30 FPS'), text: t('This computer cannot encode 60 frames per second in time.') });
}

export const screenHandlers: Pick<{ [K in keyof SessionEvents]: (payload: SessionEvents[K]) => void },
  'screen-share-started' | 'screen-share-stopped' | 'screen-share-ended' | 'screen-audio-failed' | 'screen-audio-source' | 'screen-share-stats' | 'screen-share-fps-fallback' | 'screen-viewer-stats'> = {
  'screen-viewer-stats': (stats) => {
    if (stats.peer_id === watching()?.peer_id) setViewerStats(stats);
  },
  'screen-share-started': (data) => {
    markSharing(data.peer_id, true);
    // The share we watch restarted under a new peer id: it is not followed, watching ends.
    const watched = watching();
    if (watched && watched.user_id === data.user_id && watched.peer_id !== data.peer_id) endWatching(watched, undefined);
  },
  'screen-share-stopped': (data) => {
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
    if (reason !== 'room-changed') setAppError(t('Screen sharing stopped: {reason}', { reason }));
  },
};

export { resetScreenState, isSharing as isSharingScreen, endedShare as endedShareSignal };
