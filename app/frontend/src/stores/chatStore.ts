import { resetAttachments } from './attachmentStore';
import { batch, createSignal } from 'solid-js';
import type { Channel, Message, IncomingMessage, MessageHistory } from '../types';
import { api } from '../services/api';
import { currentUser } from './authStore';
import { setAppError } from './notificationStore';
import { outboxForChannel, outboxFull, readOutbox, removeFromOutbox, saveToOutbox, type OutboxEntry } from './outbox';
import { t } from '../i18n';
import { describeError } from '../i18n/errors';
import { serverFeatures, sessionGuard } from './sessionStore';

export const [channels, setChannels] = createSignal<Channel[]>([]);
export const [activeChannel, setActiveChannel] = createSignal<Channel | null>(null);
export const [messages, setMessages] = createSignal<Message[]>([]);
export const [chatLoading, setChatLoading] = createSignal<boolean>(false);
export const [latestHistorySynced, setLatestHistorySynced] = createSignal(0);
/** Older messages exist on the server beyond the oldest one shown. */
export const [hasMoreHistory, setHasMoreHistory] = createSignal<boolean>(false);
export const [loadingOlder, setLoadingOlder] = createSignal<boolean>(false);
/** The message the next sent message answers. */
export const [replyingTo, setReplyingTo] = createSignal<Message | null>(null);

/** A message to scroll to and flash once it is on screen (from a search result). */
export const [revealTarget, setRevealTarget] = createSignal<string | null>(null);

/** The id of one of my messages to open for editing (the Up key in an empty composer). The row clears it. */
export const [editRequest, setEditRequest] = createSignal<string | null>(null);

export const HISTORY_PAGE = 50;
const LEGACY_MESSAGE_LIMIT = 4_000;
const MESSAGE_LIMIT = 32_000;

export function messageLimit(): number {
  return serverFeatures().includes('long_chat_messages') ? MESSAGE_LIMIT : LEGACY_MESSAGE_LIMIT;
}

export function messageOverLimit(content: string): number {
  let length = 0;
  for (const _point of content.trim()) length++;
  return Math.max(0, length - messageLimit());
}

type MessageChange = (items: Message[]) => Message[];
let historyChanges: MessageChange[] | undefined;
let historyCursor: string | undefined;
let channelChanges: Map<string, Channel | null> | undefined;
const receivedMessageIds = new Set<string>();

const isLocal = (id: string) => id.startsWith('local-');

function chronological(items: Message[]) {
  return items.sort((a, b) => a.timestamp - b.timestamp || (isLocal(a.id) || isLocal(b.id) ? 0 : a.id.localeCompare(b.id)));
}

export function resetChatState() {
  for (const timer of awaitingEcho.values()) clearTimeout(timer);
  awaitingEcho.clear();
  deliveryListeners.clear();
  resetAttachments();
  channelChanges = undefined;
  clearSelection();
  setChannels([]);
}

export async function loadChannels() {
  const current = sessionGuard();
  const changes = new Map<string, Channel | null>();
  channelChanges = changes;
  try {
    const list = await api.listChannels();
    if (!current() || channelChanges !== changes) return;
    const merged = new Map(list.map(channel => [channel.id, channel]));
    for (const [id, channel] of changes) {
      if (channel) merged.set(id, channel);
      else merged.delete(id);
    }
    applyChannelSnapshot([...merged.values()].sort((a, b) => a.position - b.position));
    if (!activeChannel() && merged.size) {
      const firstText = channels().find(channel => channel.channel_type === 'text') ?? channels()[0];
      void selectChannel(firstText);
    }
  } catch (err) {
    if (!current() || channelChanges !== changes) return;
    setAppError(describeError(err));
    console.error('Failed to load channels:', err);
  } finally {
    if (channelChanges === changes) channelChanges = undefined;
  }
}

/** An authenticated snapshot supersedes HTTP requests from before authentication. */
export function applyChannelSnapshot(list: Channel[]) {
  channelChanges = undefined;
  const open = activeChannel();
  batch(() => {
    setChannels(list);
    if (!open) return;
    const updated = list.find(channel => channel.id === open.id);
    if (updated?.channel_type === open.channel_type) setActiveChannel(updated);
    else clearSelection();
  });
}

function clearSelection() {
  historyChanges = undefined;
  historyCursor = undefined;
  receivedMessageIds.clear();
  batch(() => {
    setActiveChannel(null);
    setMessages([]);
    setChatLoading(false);
    setHasMoreHistory(false);
    setLoadingOlder(false);
    setReplyingTo(null);
    setRevealTarget(null);
    setEditRequest(null);
  });
}

export function handleChannelCreated(channel: Channel) {
  upsertChannel(channel);
}

export function handleChannelUpdated(channel: Channel) {
  upsertChannel(channel);
}

function upsertChannel(channel: Channel) {
  channelChanges?.set(channel.id, channel);
  setChannels(previous => [...previous.filter(candidate => candidate.id !== channel.id), channel]
    .sort((a, b) => a.position - b.position));
  if (activeChannel()?.id === channel.id) setActiveChannel(channel);
}

/** A channel was deleted: drop it, and leave it if it was open. */
export function handleChannelDeleted(channelId: string) {
  channelChanges?.set(channelId, null);
  setChannels(previous => previous.filter(channel => channel.id !== channelId));
  if (activeChannel()?.id !== channelId) return;
  const next = channels().find(channel => channel.channel_type === 'text');
  if (next) void selectChannel(next);
  else clearSelection();
}

function pendingFromOutbox(entry: OutboxEntry): Message {
  const user = currentUser();
  return {
    id: `local-${entry.client_msg_id}`,
    channel_id: entry.channel_id,
    author_id: user?.id || 'me',
    author_name: user?.display_name || user?.username || t('You'),
    content: entry.content,
    attachments: [],
    timestamp: entry.timestamp,
    client_msg_id: entry.client_msg_id,
    state: entry.failed ? 'failed' : awaitingEcho.has(entry.client_msg_id) ? 'sending' : 'unknown',
  };
}

let selectionSerial = 0;
let revealSerial = 0;
export async function selectChannel(channel: Channel, resync = false) {
  selectionSerial++;
  const changed = activeChannel()?.id !== channel.id;
  const changes: MessageChange[] = [];
  if (changed || resync) receivedMessageIds.clear();
  if (changed) historyCursor = undefined;
  const text = channel.channel_type === 'text';
  historyChanges = text ? changes : undefined;
  batch(() => {
    if (changed) {
      setMessages([]);
      setHasMoreHistory(false);
      setReplyingTo(null);
    }
    setActiveChannel(channel);
    setLoadingOlder(false);
    setChatLoading(text);
  });
  if (!text) return;

  const owner = sessionGuard();
  const isCurrent = () => owner() && historyChanges === changes && activeChannel()?.id === channel.id;
  try {
    const history = await api.fetchChannelMessages(channel.id, undefined, HISTORY_PAGE);
    if (!isCurrent()) return;
    const stored = applyHistoryPage(history, channel.id);
    batch(() => {
      const replaceStored = resync || changed || !history.has_more;
      if (replaceStored || !historyCursor) setPageCursor(stored, history.has_more);
      const waiting = outboxForChannel(channel.id).map(pendingFromOutbox);
      const previous = new Map(messages().map(message => [message.id, message]));
      const merged = new Map(replaceStored
        ? []
        : messages().filter(message => !isLocal(message.id)).map(message => [message.id, message]));
      for (const message of stored) merged.set(message.id, message);
      const reconciled = changes.reduce((items, change) => change(items), [...merged.values()]);
      setMessages(chronological([...reconciled, ...waiting.map(message => previous.get(message.id) ?? message)]));
      setChatLoading(false);
      setLatestHistorySynced(count => count + 1);
    });
  } catch (err) {
    if (!isCurrent()) return;
    setAppError(describeError(err));
    console.error('Failed to load messages for channel:', err);
  } finally {
    if (historyChanges === changes) {
      historyChanges = undefined;
      if (owner() && activeChannel()?.id === channel.id) setChatLoading(false);
    }
  }
}

function applyHistoryPage(page: MessageHistory, channelId: string): Message[] {
  const stored = chronological(page.messages.map(message => ({ ...message, channel_id: channelId })));
  const owner = currentUser()?.id;
  for (const message of stored) {
    if (message.author_id === owner && message.client_msg_id) confirmDelivery(channelId, message.client_msg_id);
  }
  return stored;
}

function setPageCursor(stored: Message[], hasMore: boolean) {
  historyCursor = stored[0]?.id;
  setHasMoreHistory(hasMore && historyCursor !== undefined);
}

/** Load before the oldest server page, even if its first message was deleted live. */
export async function loadOlder() {
  const channel = activeChannel();
  const cursor = historyCursor;
  if (!channel || !cursor || chatLoading() || loadingOlder() || !hasMoreHistory()) return;
  const owner = sessionGuard();
  const changes: MessageChange[] = [];
  historyChanges = changes;
  const isCurrent = () => owner() && historyChanges === changes && activeChannel()?.id === channel.id;
  setLoadingOlder(true);
  try {
    const page = await api.fetchChannelMessages(channel.id, undefined, HISTORY_PAGE, cursor);
    if (!isCurrent()) return;
    const stored = applyHistoryPage(page, channel.id);
    setPageCursor(stored, page.has_more);
    const older = changes.reduce((items, change) => change(items), stored);
    const waiting = new Set(outboxForChannel(channel.id).map(entry => entry.client_msg_id));
    setMessages(previous => {
      const merged = new Map(older.map(message => [message.id, message]));
      for (const message of previous) {
        if (!isLocal(message.id) || waiting.has(message.client_msg_id!)) merged.set(message.id, message);
      }
      return chronological([...merged.values()]);
    });
  } catch (err) {
    if (isCurrent()) setAppError(describeError(err));
  } finally {
    if (historyChanges === changes) {
      historyChanges = undefined;
      if (owner() && activeChannel()?.id === channel.id) setLoadingOlder(false);
    }
  }
}

type DeliveryResult = 'confirmed' | 'failed' | 'unknown';
const awaitingEcho = new Map<string, ReturnType<typeof setTimeout>>();
const deliveryListeners = new Map<string, (result: DeliveryResult) => void>();

/** A postcard preview can be closed while its message stays in the destination's outbox. */
export function observeDelivery(id: string, listener: (result: DeliveryResult) => void) {
  deliveryListeners.set(id, listener);
  return () => { deliveryListeners.delete(id); };
}

function finishAttempt(id: string, result: DeliveryResult, failure?: string) {
  clearTimeout(awaitingEcho.get(id));
  awaitingEcho.delete(id);
  if (result !== 'confirmed') {
    setMessages(previous => previous.map(message => message.id === 'local-' + id
      ? { ...message, state: result, failure } : message));
  }
  deliveryListeners.get(id)?.(result);
}

function confirmDelivery(channelId: string, id: string) {
  if (!outboxForChannel(channelId).some(entry => entry.client_msg_id === id)) return;
  removeFromOutbox(id);
  finishAttempt(id, 'confirmed');
}

/** A disconnect can lose either the request or the acknowledgement. History may still confirm it. */
export function interruptDeliveries() {
  for (const id of awaitingEcho.keys()) finishAttempt(id, 'unknown');
}

export function canQueueMessage() {
  if (!outboxFull()) return true;
  setAppError(t('The outbox is full. Wait for delivery or remove an unsent message.'));
  return false;
}

function reserve(entry: OutboxEntry) {
  if (saveToOutbox(entry)) return true;
  if (canQueueMessage()) setAppError(t('Could not save this message for retry.'));
  return false;
}

async function deliver(entry: OutboxEntry) {
  const current = sessionGuard();
  const id = entry.client_msg_id;
  const timer = setTimeout(() => {
    if (awaitingEcho.get(id) === timer && current()) finishAttempt(id, 'unknown');
  }, 30_000);
  awaitingEcho.set(id, timer);
  try {
    await api.sendTextMessage(entry.channel_id, entry.content, entry.attachments, id, entry.reply_to ?? undefined);
  } catch (err) {
    if (!current() || awaitingEcho.get(id) !== timer) return;
    saveToOutbox({ ...entry, failed: true });
    finishAttempt(id, 'failed', String(err));
    setAppError(t('Message not sent: {error}', { error: describeError(err) }));
  }
}

/** Queue an attachment for an explicitly selected text channel without changing the open chat or reply. */
export function sendPostcard(channelId: string, attachmentId: string, id: string) {
  const entry: OutboxEntry = {
    channel_id: channelId, client_msg_id: id, content: '', attachments: [attachmentId], timestamp: Math.floor(Date.now() / 1000),
  };
  if (!reserve(entry)) return false;
  void deliver(entry);
  return true;
}

/** A null result means no local slot was allocated. Leave the draft and attachments intact. */
export function sendMessage(content: string, attachments: string[] = []): Promise<void> | null {
  const current = activeChannel();
  const text = content.trim();
  if (current?.channel_type !== 'text' || (!text && !attachments.length) || messageOverLimit(text)) return null;
  const user = currentUser();
  const replied = replyingTo();
  // The server echoes this id in the stored message and in a rejection, so the pending message is
  // matched by id and never by its text.
  const clientMsgId = crypto.randomUUID();
  const optimisticMsg: Message = {
    id: `local-${clientMsgId}`,
    channel_id: current.id,
    author_id: user?.id || 'me',
    author_name: user?.display_name || user?.username || t('You'),
    content: text,
    attachments: [],
    timestamp: Math.floor(Date.now() / 1000),
    client_msg_id: clientMsgId,
    state: 'sending',
    reply_to: replied ? { message_id: replied.id, author_name: replied.author_name, snippet: replied.content.slice(0, 120) } : null,
  };
  const entry = {
    client_msg_id: clientMsgId, channel_id: current.id, content: text,
    attachments, reply_to: replied?.id ?? null, timestamp: optimisticMsg.timestamp,
  };
  if (!reserve(entry)) return null;
  setReplyingTo(null);
  setMessages((prev) => [...prev, optimisticMsg]);
  return deliver(entry);
}

/** Send a message that failed once more, with its original id. */
export async function retryMessage(id: string) {
  const message = messages().find(candidate => candidate.id === id && (candidate.state === 'failed' || candidate.state === 'unknown'));
  if (!message?.client_msg_id || message.author_id !== currentUser()?.id) return;
  const saved = outboxForChannel(message.channel_id).find((entry) => entry.client_msg_id === message.client_msg_id);
  if (!saved || !Array.isArray(saved.attachments)) {
    setAppError(t('The original message is unavailable. Attach the files again.'));
    return;
  }
  const retry = { ...saved, failed: false };
  if (!reserve(retry)) return;
  setMessages((prev) => prev.map((candidate) => (candidate.id === id ? { ...candidate, state: 'sending' as const, failure: undefined } : candidate)));
  await deliver(retry);
}

/** Drop a message that was never sent. */
export function discardFailed(id: string) {
  const message = messages().find((candidate) => candidate.id === id);
  if (message?.client_msg_id) removeFromOutbox(message.client_msg_id);
  setMessages((prev) => prev.filter((candidate) => candidate.id !== id));
}

/** The server refused a message we sent: keep exactly that one, marked as not sent, and say why. */
export function handleMessageRejected(rejection: { client_msg_id: string; code: number; message: string }) {
  const entry = readOutbox().find(candidate => candidate.client_msg_id === rejection.client_msg_id);
  if (!entry) return;
  saveToOutbox({ ...entry, failed: true });
  finishAttempt(entry.client_msg_id, 'failed', rejection.message);
  setAppError(t('Message not sent: {error}', { error: rejection.message }));
}

export function handleIncomingMessage(incoming: IncomingMessage | Message) {
  const msg: Message = 'message_id' in incoming
    ? (({ message_id, ...rest }) => ({ ...rest, id: message_id }))(incoming)
    : incoming;
  if (msg.client_msg_id && msg.author_id === currentUser()?.id) confirmDelivery(msg.channel_id, msg.client_msg_id);
  const current = activeChannel();
  if (current && msg.channel_id === current.id) {
    if (receivedMessageIds.has(msg.id)) return;
    receivedMessageIds.add(msg.id);
    historyChanges?.push(items => items.some(message => message.id === msg.id) ? items : [...items, msg]);
    // Older servers omit the client ID. Match one local row by author and content on their live echo.
    const pending = messages().find(message => isLocal(message.id) && message.author_id === msg.author_id
      && message.channel_id === msg.channel_id && (msg.client_msg_id
        ? message.client_msg_id === msg.client_msg_id
        : message.state !== 'failed' && message.content === msg.content));
    if (!msg.client_msg_id && pending?.client_msg_id) confirmDelivery(msg.channel_id, pending.client_msg_id);
    setMessages(previous => {
      const remaining = previous.filter(message => message.id !== pending?.id);
      return remaining.some(message => message.id === msg.id) ? remaining : chronological([...remaining, msg]);
    });
  }
}

// --- editing, deleting, reacting ---------------------------------------------------------------

function applyMessageChange(change: MessageChange) {
  historyChanges?.push(change);
  setMessages(change);
}

export function handleMessageEdited(edit: { message_id: string; content: string; edited_at: number }) {
  setReplyingTo(reply => reply?.id === edit.message_id
    ? { ...reply, content: edit.content, edited_at: edit.edited_at } : reply);
  applyMessageChange(previous => previous.map(message => {
    if (message.id === edit.message_id) return { ...message, content: edit.content, edited_at: edit.edited_at };
    if (message.reply_to?.message_id === edit.message_id && !message.reply_to.deleted) {
      return { ...message, reply_to: { ...message.reply_to, snippet: edit.content.replace(/\s+/g, ' ').slice(0, 120) } };
    }
    return message;
  }));
}

export function handleMessageDeleted(deleted: { message_id: string }) {
  applyMessageChange(previous => previous
    .filter(message => message.id !== deleted.message_id)
    .map(message => message.reply_to?.message_id === deleted.message_id
      ? { ...message, reply_to: { ...message.reply_to, author_name: '', snippet: '', deleted: true } }
      : message));
  if (replyingTo()?.id === deleted.message_id) setReplyingTo(null);
}

export function handleReactionChanged(change: { message_id: string; user_id: string; emoji: string; added: boolean }) {
  applyMessageChange(previous => previous.map(message => {
    if (message.id !== change.message_id) return message;
    const reactions = (message.reactions ?? []).map(r => ({ ...r, user_ids: [...r.user_ids] }));
    const entry = reactions.find(r => r.emoji === change.emoji);
    if (change.added) {
      if (!entry) reactions.push({ emoji: change.emoji, user_ids: [change.user_id] });
      else if (!entry.user_ids.includes(change.user_id)) entry.user_ids.push(change.user_id);
    } else if (entry) {
      entry.user_ids = entry.user_ids.filter(id => id !== change.user_id);
    }
    return { ...message, reactions: reactions.filter(r => r.user_ids.length > 0) };
  }));
}

/** Show someone's new display name on the messages already on screen. */
export function renameAuthor(userId: string, name: string) {
  applyMessageChange(previous => previous.map(message => message.author_id === userId ? { ...message, author_name: name } : message));
}

export async function editMessage(id: string, content: string) {
  const text = content.trim();
  if (!text || messageOverLimit(text)) return false;
  const owner = sessionGuard();
  try {
    await api.editMessage(id, text);
    return owner();
  } catch (err) {
    if (owner()) setAppError(describeError(err));
    return false;
  }
}

export async function deleteMessage(id: string) {
  try {
    await api.deleteMessage(id);
  } catch (err) {
    setAppError(describeError(err));
  }
}

/** Add your reaction, or take it back if you already reacted with this emoji. */
export async function toggleReaction(message: Message, emoji: string) {
  const me = currentUser()?.id;
  if (!me) return;
  const mine = message.reactions?.find((r) => r.emoji === emoji)?.user_ids.includes(me) ?? false;
  try {
    await api.setReaction(message.id, emoji, !mine);
  } catch (err) {
    setAppError(describeError(err));
  }
}

/** Open the channel of a search result and load history until the message is there. */
export async function revealMessage(channelId: string, messageId: string, maxPages = 20): Promise<boolean> {
  const channel = channels().find((candidate) => candidate.id === channelId);
  if (!channel) return false;
  const owner = sessionGuard();
  const attempt = ++revealSerial;
  const initial = activeChannel()?.id !== channelId || messages().length === 0 ? selectChannel(channel) : null;
  const selection = selectionSerial;
  const valid = () => owner() && attempt === revealSerial && selection === selectionSerial && activeChannel()?.id === channelId;
  if (initial) await initial;
  if (!valid()) return false;
  for (let page = 0; page < maxPages && !messages().some((message) => message.id === messageId); page++) {
    if (!hasMoreHistory()) break;
    await loadOlder();
    if (!valid()) return false;
  }
  const found = messages().some((message) => message.id === messageId);
  if (found) setRevealTarget(messageId);
  return found;
}
