import { createSignal } from 'solid-js';
import { api } from '../services/api';
import { describeError } from '../i18n/errors';
import { t } from '../i18n';
import type { IncomingRing, RingChanged, RingStatus } from '../types';
import { pushToast } from '../ui/toastStore';
import { currentUser } from './authStore';
import { flyToRoom } from './flockStore';
import { isLocallyMuted } from './localMuteStore';
import { setAppError } from './notificationStore';
import { DEFAULT_RINGTONE, isBuiltInRingtone, loopSound, startRingback, startRingtone } from './ringtones';
import { knownUsers, serverFeatures } from './sessionStore';
import { prefs } from './settingsStore';
import { boardSoundBuffer } from './soundboardStore';
import { isDeafened } from './voiceStore';

// Calls that ring. The server decides how each call ends; this only shows the cards and makes the sounds.

const SOUND_PREFIX = 'sound:';
/** Pause between two plays of a soundboard sound used as a ringtone. */
const SOUND_GAP_MS = 1200;

export type OutgoingRing = { ring_id: string; user_id: string };

const [incoming, setIncoming] = createSignal<IncomingRing | null>(null);
const [outgoing, setOutgoing] = createSignal<OutgoingRing[]>([]);
/** The call to me that is ringing now (the server allows one at a time). */
export const incomingRing = incoming;
/** People I am ringing now. */
export const outgoingRings = outgoing;

export const ringAvailable = (): boolean => serverFeatures().includes('ring');
export const personName = (userId: string): string => {
  const user = knownUsers().find((candidate) => candidate.id === userId);
  return user?.display_name || user?.username || t('Someone');
};

let stopTone = () => {};
let stopTrying = () => {};

/** Plays a ringtone until stopped: a built-in melody, or a soundboard sound (birdsong when it is gone). */
export function playRingtone(ringtone: string, volume = prefs().notifications.soundVolume): () => void {
  if (!ringtone.startsWith(SOUND_PREFIX)) return startRingtone(isBuiltInRingtone(ringtone) ? ringtone : DEFAULT_RINGTONE, volume);
  let stopped = false;
  let stop = () => {};
  void boardSoundBuffer(ringtone.slice(SOUND_PREFIX.length)).then((buffer) => {
    if (stopped) return;
    stop = buffer ? loopSound(volume, (audio, out) => {
      const source = audio.createBufferSource();
      source.buffer = buffer;
      source.connect(out);
      source.start();
      return buffer.duration * 1000 + SOUND_GAP_MS;
    }) : startRingtone(DEFAULT_RINGTONE, volume);
  });
  return () => { stopped = true; stop(); };
}

const PREVIEW_MS = 3500;
/** Lets me hear the melody I chose, once; a second press starts it again. */
export function previewRingtone(ringtone: string) {
  stopTrying();
  const stop = playRingtone(ringtone);
  const timer = setTimeout(stop, PREVIEW_MS);
  stopTrying = () => { clearTimeout(timer); stop(); };
}

const soundsOn = () => prefs().notifications.sounds && prefs().notifications.ringSounds && !isDeafened();

export function receiveRing(ring: IncomingRing) {
  stopTone();
  stopTrying();
  setIncoming(ring);
  stopTone = soundsOn() && !isLocallyMuted(ring.from_user_id) ? playRingtone(ring.ringtone) : () => {};
}

function endIncoming() {
  stopTone();
  stopTone = () => {};
  setIncoming(null);
}

let stopBack = () => {};
let backPlaying = false;
/** The caller's tone sounds while at least one call of mine rings. */
function syncRingback() {
  const wanted = outgoing().length > 0 && soundsOn();
  if (wanted === backPlaying) return;
  backPlaying = wanted;
  stopBack();
  stopBack = wanted ? startRingback(prefs().notifications.soundVolume) : () => {};
}

const OUTCOMES: Partial<Record<RingStatus, string>> = {
  declined: '{name}: call declined',
  busy: '{name}: someone is already calling them',
  do_not_disturb: '{name}: do not disturb',
  offline: '{name} is offline',
  no_answer: '{name}: no answer',
};

/** A call moved on. Returns the caller's name when it was a call to me that I missed. */
export function ringChanged({ ring_id, user_id, status }: RingChanged): string | null {
  if (user_id === currentUser()?.id) {
    const call = incoming();
    if (call?.ring_id !== ring_id || status === 'ringing') return null;
    endIncoming();
    if (status !== 'no_answer' && status !== 'cancelled') return null;
    pushToast({ kind: 'warn', title: t('Missed call from {name}', { name: call.from_name }), sticky: true });
    return call.from_name;
  }
  if (status === 'ringing') setOutgoing((list) => [...list, { ring_id, user_id }]);
  else setOutgoing((list) => list.filter((ring) => ring.ring_id !== ring_id));
  syncRingback();
  const outcome = OUTCOMES[status];
  if (outcome) pushToast({ kind: 'info', title: t(outcome, { name: personName(user_id) }) });
  return null;
}

/** Ring someone: they hear the melody I chose in the settings. */
export async function ringUser(userId: string) {
  try {
    await api.ringUser(userId, prefs().notifications.ringtone);
  } catch (err) {
    setAppError(describeError(err));
  }
}

export async function cancelRing(ringId: string) {
  try {
    await api.cancelRing(ringId);
  } catch (err) {
    setAppError(describeError(err));
  }
}

/** Answer (and go to the caller's room) or decline the call to me. */
export async function answerRing(accept: boolean) {
  const call = incoming();
  if (!call) return;
  endIncoming();
  try {
    await api.answerRing(call.ring_id, accept);
  } catch (err) {
    setAppError(describeError(err));
  }
  if (accept) await flyToRoom(call.channel_id);
}

/** The connection or the session is gone, and every call with it. */
export function resetRings() {
  endIncoming();
  setOutgoing([]);
  syncRingback();
}
