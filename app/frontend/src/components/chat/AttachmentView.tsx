import { createResource, createSignal, For, Show } from 'solid-js';
import { attachmentDownload, canPreviewImage, downloadAttachment, formatSize, imageUrl, isImage, thumbUrl } from '../../stores/attachmentStore';
import type { AttachmentInfo } from '../../types';
import { Button, Icon, Modal } from '../../ui';
import { t } from '../../i18n';
import { isVoiceNote, VoiceNotePlayer } from './VoiceNote';

/** Longest side of a preview on screen. */
const PREVIEW_MAX_WIDTH = 320;
const PREVIEW_MAX_HEIGHT = 240;
const MAX_INLINE_ORIGINAL = 1024 * 1024;

function previewSize(attachment: AttachmentInfo) {
  const width = Math.max(1, attachment.width ?? PREVIEW_MAX_WIDTH);
  const height = Math.max(1, attachment.height ?? PREVIEW_MAX_HEIGHT);
  const scale = Math.min(1, PREVIEW_MAX_WIDTH / width, PREVIEW_MAX_HEIGHT / height);
  return { width: Math.max(1, Math.round(width * scale)), height: Math.max(1, Math.round(height * scale)) };
}

function typeLabel(attachment: AttachmentInfo): string {
  const extension = attachment.filename.includes('.') ? attachment.filename.split('.').pop()!.toUpperCase() : '';
  return extension && extension.length <= 5 ? `${formatSize(attachment.size_bytes)} · ${extension}` : formatSize(attachment.size_bytes);
}

function DownloadButton(props: { attachment: AttachmentInfo; iconOnly?: boolean }) {
  const progress = () => attachmentDownload(props.attachment.id);
  const label = () => t('Download {name}', { name: props.attachment.filename });
  const progressLabel = () => t('Downloading {name}', { name: props.attachment.filename });
  const percent = () => {
    const state = progress();
    return state?.total ? Math.min(100, Math.floor(100 * state.received / state.total)) : undefined;
  };
  return (
    <div class="attachment-download col g4">
      <Button iconOnly={props.iconOnly} size={props.iconOnly ? 'sm' : undefined}
        variant={props.iconOnly ? 'ghost' : 'secondary'} icon="dl" label={label()} disabled={Boolean(progress())}
        onClick={() => void downloadAttachment(props.attachment)}>
        {props.iconOnly ? undefined : t('Download')}
      </Button>
      <Show when={progress()}>{(state) => (
        <div class="attachment-download-progress">
          <Show when={percent() !== undefined} fallback={<progress aria-label={progressLabel()} />}>
            <progress aria-label={progressLabel()} max={100} value={percent()} />
          </Show>
          <span class="fs12 t3">{formatSize(state().received)}{percent() === undefined ? '' : ` · ${percent()}%`}</span>
        </div>
      )}</Show>
    </div>
  );
}

function FileChip(props: { attachment: AttachmentInfo; onOpen?: () => void }) {
  return (
    <div class="file">
      <div class="fi"><Icon name={isImage(props.attachment) ? 'image' : 'file'} /></div>
      <div class="col grow" style={{ 'min-width': 0 }}>
        <span class="b trunc fs13" title={props.attachment.filename}>{props.attachment.filename}</span>
        <span class="t3 fs12">{typeLabel(props.attachment)}</span>
      </div>
      <Show when={props.onOpen}>
        <Button iconOnly size="sm" variant="ghost" icon="image"
          label={t('Open {name}', { name: props.attachment.filename })} onClick={props.onOpen} />
      </Show>
      <DownloadButton attachment={props.attachment} iconOnly />
    </div>
  );
}

function ImageThumb(props: { attachment: AttachmentInfo; onOpen: () => void }) {
  const [preferOriginal, setPreferOriginal] = createSignal(false);
  const [failed, setFailed] = createSignal(false);
  const [preview] = createResource(
    () => ({ attachment: props.attachment, original: preferOriginal() }),
    async ({ attachment, original }) => {
      if (attachment.has_thumb && !original) {
        try {
          return { url: await thumbUrl(attachment), original: false };
        } catch {
          // A thumbnail can be absent on disk while the original still exists.
        }
      }
      if (attachment.size_bytes > MAX_INLINE_ORIGINAL) return null;
      return imageUrl(attachment).then((url) => ({ url, original: true }), () => null);
    },
  );
  const size = () => previewSize(props.attachment);
  return (
    <Show when={!failed() && (preview.loading || preview())}
      fallback={<FileChip attachment={props.attachment}
        onOpen={props.attachment.size_bytes > MAX_INLINE_ORIGINAL ? props.onOpen : undefined} />}>
      <button type="button" class="img-thumb" disabled={preview.loading} style={{ width: `${size().width}px`, height: `${size().height}px` }}
        aria-label={t('Open {name}', { name: props.attachment.filename })} onClick={props.onOpen}>
        <Show when={!preview.loading && preview()} fallback={<span class="skel pulse" style={{ width: '100%', height: '100%', 'border-radius': 0 }} />}>
          {(image) => <img src={image().url} alt={props.attachment.filename}
            width={size().width} height={size().height} draggable={false} onError={() => {
              if (image().original) setFailed(true);
              else setPreferOriginal(true);
            }} />}
        </Show>
      </button>
    </Show>
  );
}

function ImageViewer(props: { attachment: AttachmentInfo; onClose: () => void }) {
  const [decodeFailed, setDecodeFailed] = createSignal(false);
  const [url] = createResource(() => props.attachment, (attachment) => imageUrl(attachment).catch(() => null));
  return (
    <Modal open onClose={props.onClose} title={props.attachment.filename} width="min(92vw, 1100px)">
      <div class="col g12">
        <div class="img-viewer">
          <Show when={!decodeFailed() && url()} fallback={url.loading ? <span class="spin" /> : <span class="tr">{t('The picture could not be loaded.')}</span>}>
            <img src={url() ?? undefined} alt={props.attachment.filename} onError={() => setDecodeFailed(true)} />
          </Show>
        </div>
        <div class="row g8" style={{ 'justify-content': 'flex-end' }}>
          <DownloadButton attachment={props.attachment} />
          <Button variant="primary" onClick={props.onClose}>{t('Close')}</Button>
        </div>
      </div>
    </Modal>
  );
}

/** Attachments of one message: pictures with a preview, everything else as a file chip. */
export function Attachments(props: { attachments: AttachmentInfo[] }) {
  const [opened, setOpened] = createSignal<AttachmentInfo | null>(null);
  return (
    <>
      <div class="row g12 wrap" style={{ 'align-items': 'flex-end' }}>
        <For each={props.attachments}>
          {(attachment) => (
            <Show when={canPreviewImage(attachment)} fallback={isVoiceNote(attachment) ? <VoiceNotePlayer attachment={attachment} /> : <FileChip attachment={attachment} />}>
              <ImageThumb attachment={attachment} onOpen={() => setOpened(attachment)} />
            </Show>
          )}
        </For>
      </div>
      <Show when={opened()}>{(attachment) => <ImageViewer attachment={attachment()} onClose={() => setOpened(null)} />}</Show>
    </>
  );
}
