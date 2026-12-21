import { createSignal } from 'solid-js';
import { currentSessionGeneration, currentUser, sessionGuard } from './sessionOwner';
import { activeChannel } from './chatStore';
import { api, type DownloadProgress } from '../services/api';
import type { AttachmentInfo } from '../types';
import { setAppError } from './notificationStore';
import { formatBytes, t } from '../i18n';
import { describeError } from '../i18n/errors';

/** Files go over the IPC channel as a byte array; keep them small enough for that. */
export const MAX_ATTACHMENT_BYTES = 10 * 1024 * 1024;
/** More than this in one message is refused (the composer would become a file manager). */
export const MAX_ATTACHMENTS_PER_MESSAGE = 10;

export type PendingFile = {
  key: string;
  name: string;
  size: number;
  /** `toolarge` files are never uploaded. */
  status: 'uploading' | 'ready' | 'failed' | 'toolarge';
  info?: AttachmentInfo;
  error?: string;
  /** Kept while the upload can still be repeated. */
  file?: File;
};

/** Everything attached to the message being written, in the order it was added. */
const [batches, setBatches] = createSignal(new Map<string, PendingFile[]>());
const batchKey = () => JSON.stringify([currentSessionGeneration(), currentUser()?.id, activeChannel()?.id]);
export const pendingFiles = () => batches().get(batchKey()) ?? [];
export function setPendingFiles(update: PendingFile[] | ((previous: PendingFile[]) => PendingFile[]), batch = batchKey()) {
  setBatches(previous => {
    const files = typeof update === 'function' ? update(previous.get(batch) ?? []) : update;
    const next = new Map(previous);
    if (files.length) next.set(batch, files);
    else next.delete(batch);
    return next;
  });
}

/** The uploaded files that wait for the next message. */
export const pendingAttachments = () =>
  pendingFiles().flatMap((entry) => (entry.status === 'ready' && entry.info ? [entry.info] : []));
export const uploading = () => pendingFiles().some((entry) => entry.status === 'uploading');

/** Compatibility for callers that replace the whole list of uploaded files. */
export function setPendingAttachments(update: AttachmentInfo[] | ((previous: AttachmentInfo[]) => AttachmentInfo[])) {
  const next = typeof update === 'function' ? update(pendingAttachments()) : update;
  setPendingFiles(next.map((info) => ({ key: info.id, name: info.filename, size: info.size_bytes, status: 'ready' as const, info })));
}

async function upload(key: string, file: File) {
  const batch = batchKey();
  const current = sessionGuard();
  const valid = () => current() && batches().get(batch)?.some(entry => entry.key === key);
  const patch = (change: Partial<PendingFile>) =>
    setPendingFiles(previous => previous.map(entry => entry.key === key ? { ...entry, ...change } : entry), batch);
  patch({ status: 'uploading', error: undefined });
  try {
    const bytes = Array.from(new Uint8Array(await file.arrayBuffer()));
    if (!valid()) return;
    const info = await api.uploadFile(file.name, file.type || 'application/octet-stream', bytes);
    if (valid()) patch({ status: 'ready', info, file: undefined });
  } catch (err) {
    if (valid()) patch({ status: 'failed', error: describeError(err) });
  }
}

export async function attachFile(file: File) {
  const key = crypto.randomUUID();
  if (pendingFiles().length >= MAX_ATTACHMENTS_PER_MESSAGE) {
    setAppError(t('At most {count} files fit in one message', { count: MAX_ATTACHMENTS_PER_MESSAGE }));
    return;
  }
  if (file.size > MAX_ATTACHMENT_BYTES) {
    setPendingFiles((previous) => [...previous, { key, name: file.name, size: file.size, status: 'toolarge' }]);
    return;
  }
  setPendingFiles((previous) => [...previous, { key, name: file.name, size: file.size, status: 'uploading', file }]);
  await upload(key, file);
}

/** Several files at once (drag and drop, multi-select); they upload side by side. */
export async function attachFiles(files: Iterable<File>) {
  await Promise.all(Array.from(files).map((file) => attachFile(file)));
}

export async function retryUpload(key: string) {
  const entry = pendingFiles().find((candidate) => candidate.key === key);
  if (entry?.file && entry.status === 'failed') await upload(key, entry.file);
}

/** Remove a chip, by its key or by the id of the uploaded file. */
export function removePending(keyOrId: string) {
  setPendingFiles((previous) => previous.filter((entry) => entry.key !== keyOrId && entry.info?.id !== keyOrId));
}

/** Only consume the files included in a queued message. */
export function takePending(): string[] {
  const ids = pendingAttachments().map((attachment) => attachment.id);
  setPendingFiles(previous => previous.filter(entry => entry.status !== 'ready'));
  return ids;
}

// --- showing attachments -----------------------------------------------------------------------

const THUMB_CACHE_LIMIT = 100;
const previews = new Map<string, Promise<string>>();
let session = 0;

const VOICE_AUDIO_COUNT = 16;
const VOICE_AUDIO_BYTES = 32 * 1024 * 1024;
type VoiceAudio = { url: string; size: number };
const voiceAudio = new Map<string, VoiceAudio>();
const voiceAudioLoading = new Map<string, Promise<string | undefined>>();
const [voiceAudioRevision, setVoiceAudioRevision] = createSignal(0);
let voiceAudioBytes = 0;

export function cachedVoiceAudioUrl(id: string): string | undefined {
  voiceAudioRevision();
  return voiceAudio.get(id)?.url;
}

function removeVoiceAudio(id: string, entry: VoiceAudio) {
  URL.revokeObjectURL(entry.url);
  voiceAudio.delete(id);
  voiceAudioBytes -= entry.size;
}

export function forgetVoiceAudio(id: string) {
  const entry = voiceAudio.get(id);
  if (!entry) return;
  removeVoiceAudio(id, entry);
  setVoiceAudioRevision(revision => revision + 1);
}

/** Loads on the first play and keeps recent notes subject to count and byte limits. */
export async function loadVoiceAudio(id: string): Promise<string | undefined> {
  const cached = voiceAudio.get(id);
  if (cached) {
    voiceAudio.delete(id);
    voiceAudio.set(id, cached);
    return cached.url;
  }
  const inFlight = voiceAudioLoading.get(id);
  if (inFlight) return inFlight;
  const ownerSession = session;
  const current = sessionGuard();
  const loading = api.downloadFile(id).then(bytes => {
    if (ownerSession !== session || !current()) return undefined;
    if (bytes.byteLength > VOICE_AUDIO_BYTES) throw new Error(t('Voice message exceeds the playback cache limit'));
    const url = URL.createObjectURL(new Blob([bytes], { type: 'audio/ogg' }));
    voiceAudio.set(id, { url, size: bytes.byteLength });
    voiceAudioBytes += bytes.byteLength;
    for (const [oldest, entry] of voiceAudio) {
      if (voiceAudio.size <= VOICE_AUDIO_COUNT && voiceAudioBytes <= VOICE_AUDIO_BYTES) break;
      removeVoiceAudio(oldest, entry);
    }
    setVoiceAudioRevision(revision => revision + 1);
    return url;
  }).finally(() => {
    if (voiceAudioLoading.get(id) === loading) voiceAudioLoading.delete(id);
  });
  voiceAudioLoading.set(id, loading);
  return loading;
}

/** Drop private object URLs and invalidate in-flight deliveries on logout/server switch. */
export function resetAttachments() {
  session++;
  setBatches(new Map());
  setDownloads({});
  for (const [id, entry] of voiceAudio) removeVoiceAudio(id, entry);
  voiceAudioLoading.clear();
  setVoiceAudioRevision(revision => revision + 1);
  for (const loading of previews.values()) {
    void loading.then(url => URL.revokeObjectURL(url)).catch(() => {});
  }
  previews.clear();
}

function remember(cache: Map<string, Promise<string>>, key: string, load: () => Promise<string>): Promise<string> {
  const known = cache.get(key);
  if (known) return known;
  const loading = load().catch((error) => { if (cache.get(key) === loading) cache.delete(key); throw error; });
  cache.set(key, loading);
  if (cache.size > THUMB_CACHE_LIMIT) {
    const oldest = cache.keys().next().value;
    if (oldest !== undefined) {
      void cache.get(oldest)?.then((url) => URL.revokeObjectURL(url)).catch(() => {});
      cache.delete(oldest);
    }
  }
  return loading;
}

/** A `blob:` URL for the 320 px preview (fetched once, with our login). */
export function thumbUrl(attachment: AttachmentInfo): Promise<string> {
  return remember(previews, `thumb:${attachment.id}`, async () => {
    const bytes = await api.downloadThumb(attachment.id);
    const signature = new Uint8Array(bytes, 0, Math.min(3, bytes.byteLength));
    const type = signature[0] === 0xff && signature[1] === 0xd8 && signature[2] === 0xff ? 'image/jpeg' : 'image/png';
    return URL.createObjectURL(new Blob([bytes], { type }));
  });
}

/** A `blob:` URL of the original image, for the viewer. */
export function imageUrl(attachment: AttachmentInfo): Promise<string> {
  return remember(previews, `full:${attachment.id}`, async () => {
    const bytes = await api.downloadFile(attachment.id);
    return URL.createObjectURL(new Blob([bytes], { type: attachment.content_type }));
  });
}

export const isImage = (attachment: AttachmentInfo) => attachment.content_type.startsWith('image/');
const rasterType = /^(image\/(?:png|apng|jpe?g|gif|webp|avif|bmp|x-ms-bmp))$/i;
const rasterExtension = /\.(?:png|apng|jpe?g|gif|webp|avif|bmp)$/i;

export function canPreviewImage(attachment: AttachmentInfo): boolean {
  return rasterType.test(attachment.content_type)
    || (attachment.content_type === 'application/octet-stream' && rasterExtension.test(attachment.filename));
}

const [downloads, setDownloads] = createSignal<Record<string, DownloadProgress>>({});
export const attachmentDownload = (id: string): DownloadProgress | undefined => downloads()[id];

/** Fetch an attachment (with our login) and hand it to the browser as a download. */
export async function downloadAttachment(attachment: AttachmentInfo) {
  if (attachmentDownload(attachment.id)) return;
  const started = session;
  let active = true;
  const update = (progress: DownloadProgress) => {
    if (active && started === session) setDownloads((current) => ({ ...current, [attachment.id]: progress }));
  };
  update({ received: 0, total: null });
  try {
    const bytes = await api.downloadFile(attachment.id, update);
    if (started !== session) return;
    const url = URL.createObjectURL(new Blob([bytes], { type: attachment.content_type }));
    const link = document.createElement('a');
    link.href = url;
    link.download = attachment.filename;
    link.click();
    setTimeout(() => URL.revokeObjectURL(url), 10_000);
  } catch (err) {
    if (started === session) setAppError(t('Download failed: {error}', { error: describeError(err) }));
  } finally {
    active = false;
    if (started === session) setDownloads((current) => {
      const next = { ...current };
      delete next[attachment.id];
      return next;
    });
  }
}

export const formatSize = (bytes: number): string => formatBytes(bytes);
