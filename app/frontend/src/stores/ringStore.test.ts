import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { api } from '../services/api';
import { t } from '../i18n';
import { describeError } from '../i18n/errors';
import { toasts } from '../ui/toastStore';
import { setCurrentUser } from './authStore';
import { setChannels } from './chatStore';
import { handleNoticeActivated } from './desktop';
import { answerRing, incomingRing, outgoingRings, resetRings, ringUser } from './ringStore';
import { sessionHandlers, setKnownUsers, setServerFeatures } from './sessionStore';
import { parsePrefs, updateNotifications } from './settingsStore';
import * as ringtones from './ringtones';

const lounge = { id: 'lounge', short_id: 2, name: 'Lounge', channel_type: 'voice' as const, position: 1, bitrate_kbps: 64 };
const me = { id: 'me', username: 'me', display_name: 'Me', role: 'member' as const, status: 'online' as const };
const bob = { ...me, id: 'bob', username: 'bob', display_name: 'Bob' };
const ring = { ring_id: 'r1', from_user_id: 'bob', from_name: 'bob', channel_id: 'lounge', ringtone: 'owl' };
const stopTone = vi.fn();
const stopBack = vi.fn();

beforeEach(() => {
  setCurrentUser(me);
  setKnownUsers([me, bob]);
  setChannels([lounge]);
  setServerFeatures(['ring']);
  stopTone.mockClear();
  stopBack.mockClear();
  vi.spyOn(ringtones, 'startRingtone').mockReturnValue(stopTone);
  vi.spyOn(ringtones, 'startRingback').mockReturnValue(stopBack);
  vi.spyOn(api, 'joinVoiceChannel').mockResolvedValue();
  vi.spyOn(api, 'answerRing').mockResolvedValue();
  vi.spyOn(api, 'ringUser').mockResolvedValue();
});

afterEach(() => {
  resetRings();
  updateNotifications({ sounds: true, ringSounds: true, ringtone: 'finch' });
  vi.restoreAllMocks();
});

it('plays the melody the caller chose until the call is answered, then joins the room', async () => {
  sessionHandlers['incoming-ring'](ring);
  expect(incomingRing()?.from_name).toBe('Bob');
  expect(ringtones.startRingtone).toHaveBeenCalledWith('owl', expect.any(Number));
  await answerRing(true);
  expect(stopTone).toHaveBeenCalled();
  expect(api.answerRing).toHaveBeenCalledWith('r1', true);
  expect(api.joinVoiceChannel).toHaveBeenCalled();
});

it('declining does not join, and the notification answers the same call', async () => {
  sessionHandlers['incoming-ring'](ring);
  handleNoticeActivated({ target: { kind: 'voice_room', id: 'lounge' }, action: null });
  expect(incomingRing(), 'a plain click leaves the call ringing').not.toBeNull();
  handleNoticeActivated({ target: { kind: 'voice_room', id: 'lounge' }, action: 'stay' });
  expect(incomingRing()).toBeNull();
  expect(api.answerRing).toHaveBeenCalledWith('r1', false);
  expect(api.joinVoiceChannel).not.toHaveBeenCalled();
});

it('an unknown melody becomes birdsong, and switched off sounds stay silent', () => {
  sessionHandlers['incoming-ring']({ ...ring, ringtone: 'from-the-future' });
  expect(ringtones.startRingtone).toHaveBeenCalledWith('finch', expect.any(Number));
  resetRings();
  vi.mocked(ringtones.startRingtone).mockClear();
  updateNotifications({ ringSounds: false });
  sessionHandlers['incoming-ring'](ring);
  expect(ringtones.startRingtone).not.toHaveBeenCalled();
  expect(incomingRing()).not.toBeNull();
});

it('a call nobody answered is reported as missed; a late change of another call is ignored', () => {
  sessionHandlers['incoming-ring'](ring);
  sessionHandlers['ring-changed']({ ring_id: 'old', user_id: 'me', status: 'cancelled' });
  expect(incomingRing()).not.toBeNull();
  sessionHandlers['ring-changed']({ ring_id: 'r1', user_id: 'me', status: 'no_answer' });
  expect(incomingRing()).toBeNull();
  expect(toasts().some((toast) => toast.title === t('Missed call from {name}', { name: 'Bob' }))).toBe(true);
});

it('the caller hears the tone while it rings and is told how it ended', async () => {
  updateNotifications({ ringtone: 'cuckoo' });
  await ringUser('bob');
  expect(api.ringUser).toHaveBeenCalledWith('bob', 'cuckoo');
  sessionHandlers['ring-changed']({ ring_id: 'r2', user_id: 'bob', status: 'ringing' });
  expect(outgoingRings()).toEqual([{ ring_id: 'r2', user_id: 'bob' }]);
  expect(ringtones.startRingback).toHaveBeenCalledTimes(1);
  sessionHandlers['ring-changed']({ ring_id: 'r2', user_id: 'bob', status: 'declined' });
  expect(outgoingRings()).toEqual([]);
  expect(stopBack).toHaveBeenCalled();
  expect(toasts().some((toast) => toast.title === t('{name}: call declined', { name: 'Bob' }))).toBe(true);
});

it('losing the connection ends every call', () => {
  sessionHandlers['incoming-ring'](ring);
  sessionHandlers['ring-changed']({ ring_id: 'r2', user_id: 'bob', status: 'ringing' });
  sessionHandlers['connection-lost']('gone');
  expect(incomingRing()).toBeNull();
  expect(outgoingRings()).toEqual([]);
});

it('stored settings keep a valid ringtone only', () => {
  const stored = (ringtone: unknown) => parsePrefs(JSON.stringify({ notifications: { ringtone } })).notifications.ringtone;
  expect(stored('sound:1b4e28ba-2fa1-11d2-883f-0016d3cca427')).toBe('sound:1b4e28ba-2fa1-11d2-883f-0016d3cca427');
  expect(stored('<b>')).toBe('finch');
  expect(stored(undefined)).toBe('finch');
});

it('every melody fits its period', () => {
  for (const melody of Object.values(ringtones.MELODIES)) {
    for (const [at, from, to, ms] of melody.notes) {
      expect(at + ms).toBeLessThan(melody.periodMs);
      expect(Math.min(from, to)).toBeGreaterThan(100);
    }
  }
});

it('explains refusals in the interface language', () => {
  expect(describeError('429: Too many requests, retry in 7 s')).toBe(t('Too many actions in a row. Wait {seconds} s', { seconds: '7' }));
});
