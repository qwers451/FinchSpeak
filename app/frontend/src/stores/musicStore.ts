import { createEffect, createRoot, createSignal, on } from 'solid-js';
import { api } from '../services/api';
import { describeError } from '../i18n/errors';
import type { MusicCommand, MusicEvents, MusicRoomState } from '../types';
import { activeVoiceChannel, joiningVoiceChannelId } from './voiceStore';
import { sessionGuard } from './sessionOwner';
import { serverFeatures } from './sessionStore';
import { setAppError } from './notificationStore';
import { DEFAULT_MUSIC_VOLUME, musicVolumeValue, rememberMusicVolume } from './volumeStore';

/** How often the local position is refreshed; between refreshes nothing is requested from the server. */
export const MUSIC_TICK_MS = 500;

type Snapshot = { channelId: string; state: MusicRoomState; serverMs: number; receivedAt: number };

const [snapshot, setSnapshot] = createSignal<Snapshot | null>(null);
const [clock, setClock] = createSignal(Date.now());
let timer: ReturnType<typeof setInterval> | undefined;
let volumeBeforeMute: number | null = null;
let volumeQueue = Promise.resolve();

/** Whether the room music panel is open (the room tools block and the room header open it). */
export const [musicPanelOpen, setMusicPanelOpen] = createSignal(false);

createRoot(() => {
  createEffect(on(
    () => [activeVoiceChannel()?.id, joiningVoiceChannelId()] as const,
    ([room, joining]) => {
      const current = snapshot();
      if (current && current.channelId !== room && current.channelId !== joining) resetMusic();
      if (!room) setMusicPanelOpen(false);
    },
    { defer: true },
  ));
  createEffect(on(musicAvailable, (available) => {
    if (!available) resetMusic();
  }, { defer: true }));
});

const clampUnit = (value: number) => (Number.isFinite(value) ? Math.min(1, Math.max(0, value)) : DEFAULT_MUSIC_VOLUME);

function startClock() {
  if (timer !== undefined) return;
  timer = setInterval(() => setClock(Date.now()), MUSIC_TICK_MS);
}

function stopClock() {
  if (timer === undefined) return;
  clearInterval(timer);
  timer = undefined;
}

/** Whether the server offers the room music player at all. Without it there is no button and no panel. */
export function musicAvailable(): boolean {
  return serverFeatures().includes('music');
}

/** The music state of the voice room I am in (null when I am in no room or nothing was received for it). */
export function musicState(): MusicRoomState | null {
  const current = snapshot();
  const room = activeVoiceChannel();
  if (!current || !room || room.id !== current.channelId) return null;
  return current.state;
}

/** The room the current music state belongs to. */
export const musicChannelId = (): string | null => snapshot()?.channelId ?? null;

/**
 * Where the track is now, in ms. Built from the last server state and the local clock:
 * the paused position stays, a playing one moves on.
 */
export function musicPosition(): number {
  const current = snapshot();
  const playing = musicState()?.playing;
  if (!current || !playing) return 0;
  if (playing.paused) return playing.position_ms;
  const atSend = playing.position_ms + Math.max(0, current.serverMs - playing.at_server_ms);
  return atSend + Math.max(0, clock() - current.receivedAt);
}

export function applyMusicState(payload: MusicEvents['music-state']) {
  const channel = payload.channel_id;
  if (!musicAvailable() || (channel !== activeVoiceChannel()?.id && channel !== joiningVoiceChannelId())) return;
  const previous = snapshot();
  const now = Date.now();
  const roomChanged = previous?.channelId !== payload.channel_id;
  setSnapshot({ channelId: payload.channel_id, state: payload.state, serverMs: payload.server_ms, receivedAt: now });
  setClock(now);
  if (payload.state.playing) startClock();
  else stopClock();
  // The player keeps its own gain; give it my remembered volume when a room's music starts for me.
  if (roomChanged) void queueVolume((current) => api.musicSetVolume(current));
}

export function applyMusicError(payload: MusicEvents['music-error']) {
  setAppError(describeError(payload.message));
}

/** Handlers for the music events; subscribed in `services/sessionEvents.ts`. */
export const musicHandlers: { [K in keyof MusicEvents]: (payload: MusicEvents[K]) => void } = {
  'music-state': applyMusicState,
  'music-error': applyMusicError,
};

/** Sends a queue or playback command. A refused command shows its reason. */
export async function sendMusicCommand(command: MusicCommand): Promise<void> {
  try {
    await api.musicCommand(command);
  } catch (error) {
    setAppError(describeError(error));
  }
}

/** My room music volume, 0..1, remembered between launches. */
export const musicVolume = (): number => musicVolumeValue();

/** Applies volume changes in order, persisting each one after the player accepts it. */
function queueVolume(change: (previous: number) => Promise<(() => void) | void>): Promise<void> {
  const currentSession = sessionGuard();
  volumeQueue = volumeQueue.then(async () => {
    if (!currentSession()) return;
    try {
      const commit = await change(musicVolume());
      if (currentSession()) commit?.();
    } catch (error) {
      if (currentSession()) setAppError(describeError(error));
    }
  });
  return volumeQueue;
}

export function setMusicVolume(value: number): Promise<void> {
  const volume = clampUnit(value);
  return queueVolume(async () => {
    await api.musicSetVolume(volume);
    return () => rememberMusicVolume(volume);
  });
}

/** "Turn music off for me": 0 while remembering the previous volume; a second press restores it. */
export function toggleMusicMute(): Promise<void> {
  return queueVolume(async (current) => {
    const volume = current > 0 ? 0 : volumeBeforeMute ?? DEFAULT_MUSIC_VOLUME;
    await api.musicSetVolume(volume);
    return () => {
      volumeBeforeMute = current > 0 ? current : null;
      rememberMusicVolume(volume);
    };
  });
}

/** Forget the room's music (the user left it or the session ended). */
export function resetMusic() {
  stopClock();
  setSnapshot(null);
  setMusicPanelOpen(false);
}
