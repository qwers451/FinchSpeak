import { createEffect, createMemo, createSignal, For, onCleanup, Show } from 'solid-js';
import { Portal } from 'solid-js/web';
import { t } from '../../i18n';
import { api } from '../../services/api';
import { canPreviewImage } from '../../stores/attachmentStore';
import type { AttachmentInfo, HistoryMessage } from '../../types';
import { Button, Icon, Modal } from '../../ui';
import { Attachments, FileChip } from './AttachmentView';
import { dayLabel, clock } from './chatFormat';

const PAGE = 36;
const SCAN_PAGES = 3;

function Gallery(props: { channelId: string; onClose: () => void }) {
  const [images, setImages] = createSignal(true);
  const [query, setQuery] = createSignal('');
  const [history, setHistory] = createSignal<{ file: AttachmentInfo; message: HistoryMessage; text: string }[]>([]);
  const [limit, setLimit] = createSignal(PAGE);
  const [pagesLeft, setPagesLeft] = createSignal(SCAN_PAGES);
  const [more, setMore] = createSignal(true);
  const [failed, setFailed] = createSignal(false);
  const [busy, setBusy] = createSignal(false);
  let cursor: string | undefined;
  let closed = false;
  onCleanup(() => { closed = true; });

  const results = createMemo(() => {
    const terms = query().toLowerCase().trim().split(/\s+/);
    return history().filter(({ file, text }) =>
      canPreviewImage(file) === images() && terms.every(term => text.includes(term)));
  });
  const visible = () => results().slice(0, limit());
  async function load() {
    setBusy(true);
    try {
      const page = await api.fetchChannelMessages(props.channelId, undefined, 100, cursor, true);
      if (closed) return;
      if (page.channel_id !== props.channelId) { setFailed(true); return; }
      setPagesLeft(left => left - 1);
      const oldest = page.messages[0]?.id;
      setMore(Boolean(page.has_more && oldest && oldest !== cursor));
      cursor = oldest;
      // Keep entry identity across page loads so Solid preserves the active viewer.
      const rows = page.messages.slice().reverse().flatMap(message => message.attachments.map(file => ({
        file, message, text: [file.filename, message.author_name, message.content, file.content_type].join(' ').toLowerCase(),
      })));
      setHistory(current => [...current, ...rows]);
    } catch {
      setFailed(true);
    } finally {
      if (!closed) setBusy(false);
    }
  }
  // Old servers ignore attachments_only. Continue through pages without attachments too.
  createEffect(() => {
    if (!busy() && !failed() && more() && pagesLeft() > 0 && results().length < limit()) void load();
  });
  let list!: HTMLDivElement;
  function reset() {
    list.scrollTop = 0;
    setLimit(PAGE);
  }
  return <Portal>
    <Modal open onClose={props.onClose} title={t('Channel attachments')} width="min(94vw, 920px)">
      <div class="channel-gallery">
        <div class="row wrap g8">
          <Button size="sm" label={t('Images')} aria-pressed={images()} variant={images() ? 'primary' : 'ghost'}
            onClick={() => { reset(); setImages(true); }}>{t('Images')}</Button>
          <Button size="sm" label={t('Files')} aria-pressed={!images()} variant={!images() ? 'primary' : 'ghost'}
            onClick={() => { reset(); setImages(false); }}>{t('Files')}</Button>
          <div class="input grow">
            <Icon name="search" size="sm" />
            <input data-autofocus aria-label={t('Search attachments')} placeholder={t('Filename, author or message')}
              onInput={event => { reset(); setQuery(event.currentTarget.value); }} />
          </div>
        </div>
        <div class="gallery-scroll" ref={list}>
          <div class="gallery-grid" classList={{ 'gallery-files': !images() }}>
            <For each={visible()}>{({ file, message }) =>
              <div class="gallery-entry col g4">
                <Show when={images()} fallback={<FileChip attachment={file} />}>
                  <Attachments attachments={[file]} gallery={results().map(entry => entry.file)} />
                </Show>
                <Show when={images()}><span class="trunc fs13" title={file.filename}>{file.filename}</span></Show>
                <span class="trunc t3 fs12">{message.author_name} · {dayLabel(message.timestamp)} {clock(message.timestamp)}</span>
              </div>}
            </For>
          </div>
          <div class="row center g8 t3 fs13" role="status">
            <Show when={busy()}><span class="spin mini" />{t('Searching…')}</Show>
            <Show when={failed()}>{t('Search failed')}<Button size="sm" onClick={() => setFailed(false)}>{t('Retry')}</Button></Show>
            <Show when={!busy() && !failed() && (more() || results().length > limit())}>
              <Button variant="secondary" onClick={() => { setPagesLeft(SCAN_PAGES); setLimit(n => n + PAGE); }}>{t('Load more')}</Button>
            </Show>
            <Show when={!failed() && !more() && !results().length}>{t('Nothing found.')}</Show>
          </div>
        </div>
      </div>
    </Modal>
  </Portal>;
}

export function ChannelGallery(props: { channelId: string }) {
  const [open, setOpen] = createSignal(false);
  return <>
    <Button iconOnly variant="ghost" icon="image" label={t('Channel attachments')} onClick={() => setOpen(true)} />
    <Show when={open()}><Gallery channelId={props.channelId} onClose={() => setOpen(false)} /></Show>
  </>;
}
