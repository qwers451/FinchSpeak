import { createEffect, createRoot, createSignal, on } from 'solid-js';
import { api } from '../services/api';
import { describeError } from '../i18n/errors';
import { t } from '../i18n';
import type { ActivityCommand, ActivityKind, RoomActivityEvent, RoomActivityState } from '../types';
import { pushToast } from '../ui/toastStore';
import { currentUser } from './authStore';
import { setAppError } from './notificationStore';
import { personName } from './ringStore';
import { serverFeatures } from './sessionStore';
import { playTone } from './tones';
import { activeVoiceChannel } from './voiceStore';

// The activity of the voice room I am in. The server owns it; this keeps the last state it sent.

export const ACTIVITY_NAMES: Record<ActivityKind, string> = { double: 'Double Act', chess: 'Chess', wheel: 'Wheel of fortune', melody: 'Guess the melody' };

type Snapshot = { channelId: string; state: RoomActivityState | null; /** Server clock minus mine. */ offset: number };
const [snapshot, setSnapshot] = createSignal<Snapshot | null>(null);

export const [activityPanelOpen, setActivityPanelOpen] = createSignal(false);
// Leaving the room closes the window, so joining again does not pop it open.
createRoot(() => createEffect(on(activeVoiceChannel, (room) => { if (!room) setActivityPanelOpen(false); }, { defer: true })));

export const activitiesAvailable = (): boolean => serverFeatures().includes('room-activities');

/** What my room is playing (null: nothing, or I am in no room). */
export function roomActivity(): RoomActivityState | null {
  const current = snapshot();
  return current && current.channelId === activeVoiceChannel()?.id ? current.state : null;
}

/** The server's clock now. Not reactive: read it from a timer. */
export const serverNow = (): number => Date.now() + (snapshot()?.offset ?? 0);

/** It is my move in the chess game of my room. */
export function isMyChessTurn(state = roomActivity()): boolean {
  const activity = state?.activity;
  if (activity?.kind !== 'chess' || activity.legal.length === 0) return false;
  return activity[activity.turn] === currentUser()?.id;
}

export function applyRoomActivity({ channel_id, state, server_ms }: RoomActivityEvent) {
  const previous = snapshot();
  const known = previous?.channelId === channel_id;
  const wasMyTurn = isMyChessTurn(known ? previous.state : null);
  setSnapshot({ channelId: channel_id, state, offset: server_ms - Date.now() });
  if (activityPanelOpen() || !known || !state) return;
  if (state.activity_id !== previous.state?.activity_id) {
    if (state.started_by === currentUser()?.id) return;
    pushToast({
      kind: 'info',
      title: t('{name} started an activity: {activity}', { name: personName(state.started_by), activity: t(ACTIVITY_NAMES[state.activity.kind]) }),
      action: { label: t('Open'), run: () => setActivityPanelOpen(true) },
    });
  } else if (!wasMyTurn && isMyChessTurn(state)) {
    playTone('mention');
  }
}

export async function sendActivity(command: ActivityCommand): Promise<void> {
  try {
    await api.roomActivity(command);
  } catch (err) {
    setAppError(describeError(err));
  }
}

export function resetRoomActivity() {
  setSnapshot(null);
  setActivityPanelOpen(false);
}
