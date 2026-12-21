import { currentUser, sessionServer } from './authStore';

// Messages that could not be sent are kept here so they survive a restart and can be sent again
// with the same client id (the server ignores a second copy of an id it already stored).
export interface OutboxEntry {
  client_msg_id: string;
  channel_id: string;
  content: string;
  attachments: string[];
  reply_to?: string | null;
  timestamp: number;
  failed?: boolean;
}

// The legacy finchspeak.outbox has no owner. Never read, migrate or erase it.
function storageKey(): string | null {
  const id = currentUser()?.id;
  if (!id) return null;
  try {
    const url = new URL(sessionServer().trim());
    if (url.origin === 'null') return null;
    const server = url.origin + url.pathname.replace(/\/+$/, '');
    return 'finchspeak.outbox.v2:' + JSON.stringify([server, id]);
  } catch { return null; }
}
const MAX_ENTRIES = 50;

export function readOutbox(): OutboxEntry[] {
  try {
    const key = storageKey();
    if (!key) return [];
    const parsed = JSON.parse(localStorage.getItem(key) ?? '[]');
    return Array.isArray(parsed) ? parsed.filter((entry) => entry && typeof entry.client_msg_id === 'string' && typeof entry.channel_id === 'string') : [];
  } catch {
    return [];
  }
}

function write(entries: OutboxEntry[]): boolean {
  try {
    const key = storageKey();
    if (!key) return false;
    localStorage.setItem(key, JSON.stringify(entries));
    return true;
  } catch { return false; }
}

export function outboxFull() {
  return readOutbox().length >= MAX_ENTRIES;
}

export function saveToOutbox(entry: OutboxEntry): boolean {
  const others = readOutbox().filter(existing => existing.client_msg_id !== entry.client_msg_id);
  return others.length < MAX_ENTRIES && write([...others, entry]);
}

export function removeFromOutbox(clientMsgId: string) {
  const entries = readOutbox();
  if (entries.some((entry) => entry.client_msg_id === clientMsgId)) write(entries.filter((entry) => entry.client_msg_id !== clientMsgId));
}

export function outboxForChannel(channelId: string): OutboxEntry[] {
  return readOutbox().filter((entry) => entry.channel_id === channelId);
}

export function clearOutbox() {
  const key = storageKey();
  if (key) try { localStorage.removeItem(key); } catch { /* nothing to clear */ }
}
