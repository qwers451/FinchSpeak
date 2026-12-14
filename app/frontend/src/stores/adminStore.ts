import { createSignal } from 'solid-js';
import { t } from '../i18n';
import { api } from '../services/api';
import { currentUser } from './authStore';
import { knownUsers, sessionGuard } from './sessionStore';
import type { AdminUser, AuditEntry, Invite, ServerOverview } from '../types';
import { setAppError } from './notificationStore';
import { describeError } from '../i18n/errors';

/** Moderators can act on members. Administrators can act on anyone except themselves. */
export function mayModerate(userId: string): boolean {
  const actor = currentUser();
  if (!actor || actor.id === userId) return false;
  if (actor.role === 'admin') return true;
  return actor.role === 'moderator' && (knownUsers().find((user) => user.id === userId)?.role ?? 'member') === 'member';
}

export const [adminOpen, setAdminOpen] = createSignal(false);
export const [invites, setInvites] = createSignal<Invite[]>([]);
export const [members, setMembers] = createSignal<AdminUser[]>([]);

export function resetAdminState() {
  setAdminOpen(false);
  setInvites([]);
  setMembers([]);
  setAuditEntries([]);
  setAuditHasMore(false);
  setOverview(null);
}

export async function loadInvites() {
  const current = sessionGuard();
  try {
    const result = await api.listInvites();
    if (current()) setInvites(result);
  } catch (err) {
    if (current()) setAppError(describeError(err));
  }
}

/** Create a code and refresh the list; returns the new code (or null if it failed). */
export async function createInvite(maxUses: number, expiresHours: number): Promise<string | null> {
  const current = sessionGuard();
  try {
    const invite = await api.createInvite(maxUses, expiresHours);
    if (current()) await loadInvites();
    return current() ? invite.code : null;
  } catch (err) {
    if (current()) setAppError(describeError(err));
    return null;
  }
}

export async function revokeInvite(code: string) {
  const current = sessionGuard();
  try {
    await api.revokeInvite(code);
    if (current()) await loadInvites();
  } catch (err) {
    if (current()) setAppError(describeError(err));
  }
}

export async function loadMembers() {
  const current = sessionGuard();
  try {
    const result = await api.adminUsers();
    if (current()) setMembers(result);
  } catch (err) {
    if (current()) setAppError(describeError(err));
  }
}

export type MemberAction = 'kick' | 'ban' | 'unban' | 'make-admin' | 'make-moderator' | 'make-member';

/** Run a moderation action on a member and refresh the list (errors are shown, not thrown). `durationSecs`: a ban for that long. */
export async function moderate(userId: string, action: MemberAction, durationSecs?: number) {
  const current = sessionGuard();
  try {
    if (action === 'kick') await api.kickUser(userId);
    else if (action === 'ban') await (durationSecs ? api.banUser(userId, durationSecs) : api.banUser(userId));
    else if (action === 'unban') await api.unbanUser(userId);
    else await api.setUserRole(userId, action === 'make-admin' ? 'admin' : action === 'make-moderator' ? 'moderator' : 'member');
  } catch (err) {
    if (current()) setAppError(describeError(err));
  }
  if (current()) await loadMembers();
}

/** A temporary password for a member (shown once by the caller); null if it failed, and the error is shown. */
export async function resetPassword(userId: string): Promise<string | null> {
  const current = sessionGuard();
  try {
    const password = await api.resetPassword(userId);
    return current() ? password : null;
  } catch (err) {
    if (current()) setAppError(describeError(err));
    return null;
  }
}

// --- action log -----------------------------------------------------------------------------

export const AUDIT_PAGE = 50;
export const [auditEntries, setAuditEntries] = createSignal<AuditEntry[]>([]);
export const [auditHasMore, setAuditHasMore] = createSignal(false);

/** Newest entries (replaces the list). */
export async function loadAudit() {
  const current = sessionGuard();
  try {
    const page = await api.auditLog(undefined, AUDIT_PAGE);
    if (!current()) return;
    setAuditEntries(page);
    setAuditHasMore(page.length === AUDIT_PAGE);
  } catch (err) {
    if (current()) setAppError(describeError(err));
  }
}

/** The next older page. */
export async function loadMoreAudit() {
  const current = sessionGuard();
  const last = auditEntries()[auditEntries().length - 1];
  if (!last) return;
  try {
    const page = await api.auditLog(last.id, AUDIT_PAGE);
    if (!current()) return;
    const known = new Set(auditEntries().map((entry) => entry.id));
    setAuditEntries([...auditEntries(), ...page.filter((entry) => !known.has(entry.id))]);
    setAuditHasMore(page.length === AUDIT_PAGE);
  } catch (err) {
    if (current()) setAppError(describeError(err));
  }
}

/** One line for an entry, in words. */
export function describeAudit(entry: AuditEntry): string {
  const target = entry.target ?? '';
  const details = entry.details ?? '';
  const line = (): string => {
    switch (entry.action) {
      case 'kick': return t('kicked {target}', { target });
      case 'ban': return entry.details && entry.details !== 'permanent' ? t('banned {target} for a while', { target }) : t('banned {target}', { target });
      case 'unban': return t('lifted the ban of {target}', { target });
      case 'password_reset': return t('password reset: {target}', { target });
      case 'role_changed': return t('changed the role of {target} ({details})', { target, details });
      case 'message_deleted': return t('deleted a message of someone else');
      case 'channel_created': return t('created the channel {target}', { target });
      case 'channel_deleted': return t('deleted the channel {target}', { target });
      case 'invite_created': return t('created the invitation {target}', { target });
      case 'invite_revoked': return t('revoked the invitation {target}', { target });
      case 'registration_changed': return t('set registration to {details}', { details: entry.details ?? '?' });
      case 'backup': return t('made a backup');
      case 'voice_kick': return t('sent {target} out of the voice room', { target });
      case 'voice_mute': return t('silenced {target} in the voice room', { target });
      case 'voice_unmute': return t('un-silenced {target} in the voice room', { target });
      default: return `${entry.action} ${target}`;
    }
  };
  return line().trim();
}

// --- server page ----------------------------------------------------------------------------

export const [overview, setOverview] = createSignal<ServerOverview | null>(null);

export async function loadOverview() {
  const current = sessionGuard();
  try {
    const result = await api.serverOverview();
    if (current()) setOverview(result);
  } catch (err) {
    if (current()) setAppError(describeError(err));
  }
}

export async function changeRegistration(mode: 'open' | 'invite') {
  const current = sessionGuard();
  try {
    await api.setRegistration(mode);
  } catch (err) {
    if (current()) setAppError(describeError(err));
  }
  if (current()) await loadOverview();
}

export async function makeBackup(): Promise<boolean> {
  const current = sessionGuard();
  try {
    await api.backupNow();
    if (current()) await loadOverview();
    return current();
  } catch (err) {
    if (current()) setAppError(describeError(err));
    return false;
  }
}

/** Staff: move someone who is in a voice room into another voice channel. */
export async function moveVoice(userId: string, peerId: number, channelId: string) {
  const current = sessionGuard();
  try {
    await api.moveVoice(userId, peerId, channelId);
  } catch (err) {
    if (current()) setAppError(describeError(err));
  }
}

/** Staff action on someone in a voice room. */
export async function moderateVoice(userId: string, action: 'kick' | 'mute' | 'unmute', peerId: number) {
  const current = sessionGuard();
  try {
    await api.moderateVoice(userId, action, peerId);
  } catch (err) {
    if (current()) setAppError(describeError(err));
  }
}
