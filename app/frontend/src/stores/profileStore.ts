import { api } from '../services/api';
import { currentUser, logoutUser, setCurrentUser } from './authStore';
import { sessionGuard, sessions, setSessions } from './sessionStore';
import { setProfileMessage, setProfileOpen } from './profileState';
import { setAppError } from './notificationStore';
import { t } from '../i18n';
import type { DeviceSession, UserStatus } from '../types';
import { describeError } from '../i18n/errors';

export { profileOpen, setProfileOpen, profileMessage, setProfileMessage } from './profileState';

export async function saveDisplayName(name: string): Promise<boolean> {
  const stillCurrent = sessionGuard();
  try {
    const user = await api.updateProfile(name);
    if (!stillCurrent() || currentUser()?.id !== user.id) return false;
    setCurrentUser(user);
    setProfileMessage('Name changed.');
    return true;
  } catch (err) {
    if (stillCurrent()) setAppError(describeError(err));
    return false;
  }
}

export async function savePassword(current: string, next: string, again: string): Promise<boolean> {
  const stillCurrent = sessionGuard();
  if (next !== again) {
    setAppError(t('The new passwords do not match'));
    return false;
  }
  try {
    await api.changePassword(current, next);
    if (!stillCurrent()) return false;
    setProfileMessage('Password changed. Other devices are signed out.');
    return true;
  } catch (err) {
    if (stillCurrent()) setAppError(describeError(err));
    return false;
  }
}

export { sessions };

/** Fetch the signed-in devices of this account. */
export async function loadSessions(): Promise<DeviceSession[]> {
  const stillCurrent = sessionGuard();
  if (!currentUser()) return [];
  try {
    const list = await api.listSessions();
    if (!stillCurrent()) return sessions();
    setSessions(list);
    return list;
  } catch (err) {
    if (stillCurrent()) setAppError(describeError(err));
    return sessions();
  }
}

/** Sign one device out; for this computer that is a normal log out. */
export async function endSession(id: string): Promise<void> {
  const stillCurrent = sessionGuard();
  if (sessions().find((s) => s.id === id)?.current) {
    setProfileOpen(false);
    setProfileMessage(null);
    await logoutUser();
    return;
  }
  try {
    await api.endSession(id);
  } catch (err) {
    if (stillCurrent()) setAppError(describeError(err));
  }
  if (stillCurrent()) await loadSessions();
}

export async function endOtherSessions(): Promise<void> {
  const stillCurrent = sessionGuard();
  try {
    await api.endOtherSessions();
  } catch (err) {
    if (stillCurrent()) setAppError(describeError(err));
  }
  if (stillCurrent()) await loadSessions();
}

export const STATUS_TEXT_MAX = 80;
export const MAX_AVATAR_BYTES = 2 * 1024 * 1024;
export type AvatarSaveFailure = { kind: 'local' | 'external'; message: string };

/** Choose how you appear to others, with an optional line of text. */
export async function saveStatus(status: UserStatus, text: string): Promise<boolean> {
  const stillCurrent = sessionGuard();
  try {
    await api.setStatus(status, text.trim().slice(0, STATUS_TEXT_MAX) || null);
    return stillCurrent();
  } catch (err) {
    if (stillCurrent()) setAppError(describeError(err));
    return false;
  }
}

/** Send a picture (already cropped by the dialog) to the server; returns the reason when it fails. */
export async function saveAvatar(bytes: Uint8Array, contentType: string): Promise<AvatarSaveFailure | null> {
  const stillCurrent = sessionGuard();
  if (bytes.length > MAX_AVATAR_BYTES) return { kind: 'local', message: 'The picture must be smaller than 2 MB' };
  try {
    const user = await api.uploadAvatar(Array.from(bytes), contentType);
    const me = currentUser();
    if (stillCurrent() && me?.id === user.id) setCurrentUser({ ...me, avatar_url: user.avatar_url });
    return null;
  } catch (err) {
    if (!stillCurrent()) return null;
    return { kind: 'external', message: String(err).replace(/^Error:\s*/, '') };
  }
}

export async function deleteAvatar(): Promise<boolean> {
  const stillCurrent = sessionGuard();
  try {
    await api.removeAvatar();
    if (!stillCurrent()) return false;
    const me = currentUser();
    if (me) setCurrentUser({ ...me, avatar_url: null });
    return true;
  } catch (err) {
    if (stillCurrent()) setAppError(describeError(err));
    return false;
  }
}
