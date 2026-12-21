import { createEffect, createMemo, createSignal, For, on, onCleanup, onMount, Show } from 'solid-js';
import { markRead, typingNames, unread } from '../stores/activityStore';
import { attachFiles } from '../stores/attachmentStore';
import { currentUser } from '../stores/authStore';
import { activeChannel, chatLoading, hasMoreHistory, latestHistorySynced, loadingOlder, loadOlder, messages, revealTarget, setRevealTarget, setReplyingTo } from '../stores/chatStore';
import type { Message } from '../types';
import { FinchBird } from '../ui/FinchBird';
import { Button, Icon, pushToast } from '../ui';
import { rowInfo } from './chat/chatFormat';
import { Composer } from './chat/Composer';
import { plural, t } from '../i18n';
import { ChannelGallery } from './chat/ChannelGallery';
import { SearchBox } from './chat/SearchBox';
import { MessageItem } from './chat/MessageItem';
import { MAX_WAVE_ITEMS, prefersReducedMotion } from '../ui/motion';

/** Closer than this to the bottom counts as "reading the latest messages". */
const STICK_TO_BOTTOM_PX = 96;
/** Loading older messages starts when the list is scrolled this close to the top. */
const LOAD_OLDER_PX = 160;

/**
 * A row's identity. A message we sent is listed as pending (`local-<client_msg_id>`) and then replaced by the
 * server's copy with its own id; keying by author and client id (client ids are only unique per sender) keeps one row (one DOM node, one enter animation)
 * across that replacement.
 */
const rowKey = (message: Message) => (message.client_msg_id ? `${message.author_id}:${message.client_msg_id}` : message.id);

function Skeleton() {
  return (
    <div class="col g16" style={{ padding: '16px 20px' }} aria-label={t('Loading messages')} role="status">
      <For each={[140, 100, 120]}>
        {(width, index) => (
          <div class="row g12" style={{ 'align-items': 'flex-start', '--i': String(index()) }}>
            <span class="skel pulse" style={{ width: '40px', height: '40px', 'border-radius': '50%', flex: 'none' }} />
            <div class="col g8 grow">
              <span class="skel pulse" style={{ height: '12px', width: `${width}px` }} />
              <span class="skel pulse" style={{ height: '12px', width: `${90 - index() * 20}%` }} />
              <Show when={index() === 1}><span class="skel pulse" style={{ height: '12px', width: '40%' }} /></Show>
            </div>
          </div>
        )}
      </For>
    </div>
  );
}

export function ChatArea() {
  const [now, setNow] = createSignal(Date.now());
  const [divider, setDivider] = createSignal<string | null>(null);
  const [dragging, setDragging] = createSignal(false);
  const [unseen, setUnseen] = createSignal(0);
  /** More than a screen above the bottom: the jump-to-latest button shows. */
  const [away, setAway] = createSignal(false);
  let list: HTMLDivElement | undefined;
  let root: HTMLElement | undefined;
  let dragDepth = 0;

  // Typing hints expire on their own: re-evaluate twice a second.
  const timer = setInterval(() => setNow(Date.now()), 500);
  onCleanup(() => clearInterval(timer));

  // Items are keyed by message id so a change elsewhere (a new message, a reaction, the clock) never
  // rebuilds a message that is being edited or has its emoji picker open.
  const [today, setToday] = createSignal(Date.now());
  const dayTimer = setInterval(() => setToday(Date.now()), 60_000);
  onCleanup(() => clearInterval(dayTimer));
  // Messages that play the enter wave, with their stagger index: the last few when a channel opens, then each new one.
  const [entering, setEntering] = createSignal<Map<string, number>>(new Map());
  let waveChannel: string | null | undefined;
  let waveNewest: string | undefined;
  createEffect(() => {
    const channelId = activeChannel()?.id ?? null;
    const all = messages();
    const newest = all[all.length - 1] && rowKey(all[all.length - 1]);
    if (channelId !== waveChannel || waveNewest === undefined) {
      waveChannel = channelId;
      waveNewest = newest;
      setEntering(new Map(all.slice(-MAX_WAVE_ITEMS).map((message, index) => [rowKey(message), index])));
      return;
    }
    if (newest !== undefined && newest !== waveNewest) {
      waveNewest = newest;
      if (!loadingOlder()) setEntering(new Map([[newest, 0]]));
    }
  });
  const byId = createMemo(() => new Map(messages().map((message) => [rowKey(message), message])));
  const ids = createMemo(() => messages().map(rowKey));
  const lastStored = (channelId: string) => messages().findLast(message => message.channel_id === channelId && !message.state)?.id;
  let firstReadPending = true;
  const readDisplayed = () => {
    const channelId = activeChannel()?.id;
    if (!channelId || chatLoading() || !document.hasFocus()) return;
    const latest = lastStored(channelId);
    if (!latest) return;
    firstReadPending = false;
    markRead(channelId, latest);
  };
  const nearBottom = () => !list || list.scrollHeight - list.scrollTop - list.clientHeight < STICK_TO_BOTTOM_PX;
  const measure = () => { if (list) setAway(list.scrollHeight - list.scrollTop - list.clientHeight > list.clientHeight); };
  // Pictures load after the text: if the reader was at the bottom, keep them there as the list grows.
  let stuck = true;
  const toBottom = () => { if (list) list.scrollTop = list.scrollHeight; stuck = true; setUnseen(0); measure(); };
  /** The jump button: smooth, or instant when the reader asked for less motion. */
  // The count clears when the list reaches the bottom (onScroll), not on click: it stays while the jump runs.
  const jumpToLatest = () => {
    if (!list) return;
    list.scrollTo({ top: list.scrollHeight, behavior: prefersReducedMotion() ? 'auto' : 'smooth' });
  };

  /** Where a channel opens: at the "New messages" divider when there is one, otherwise at the latest message. */
  let openPending = false;
  const positionOnOpen = () => {
    openPending = false;
    queueMicrotask(() => {
      const target = list?.querySelector('.daysep.new');
      if (target) target.scrollIntoView({ block: 'center' });
      else toBottom();
    });
  };
  // Remember the divider before the receipt clears the unread count.
  createEffect(on(() => activeChannel()?.id, (channelId) => {
    setDivider(channelId ? unread()[channelId]?.firstUnreadId ?? null : null);
    setUnseen(0);
    firstReadPending = true;
    openPending = true;
    if (messages().length > 0) positionOnOpen();
    readDisplayed();
  }));

  createEffect(on(latestHistorySynced, () => {
    if (firstReadPending || nearBottom()) readDisplayed();
  }, { defer: true }));

  onMount(() => {
    const onFocus = () => { if (firstReadPending || nearBottom()) readDisplayed(); };
    window.addEventListener('focus', onFocus);
    onCleanup(() => window.removeEventListener('focus', onFocus));
  });

  // New messages: follow them when at the bottom (or when they are ours), otherwise say how many.
  let knownLast: string | null = null;
  createEffect(() => {
    const all = messages();
    const newest = all[all.length - 1];
    const channel = activeChannel();
    if (!newest || !channel) { knownLast = null; return; }
    const isNew = knownLast !== null && rowKey(newest) !== knownLast && !loadingOlder();
    knownLast = rowKey(newest);
    if (openPending) { positionOnOpen(); return; }
    measure();
    if (!isNew) return;
    const ours = newest.author_id === currentUser()?.id;
    if (ours || nearBottom()) {
      queueMicrotask(toBottom);
      readDisplayed();
    } else {
      setUnseen((count) => count + 1);
    }
  });

  // Older messages arrive above: keep what the user is reading where it is.
  let heightBefore = 0;
  createEffect(on(loadingOlder, (loading) => {
    if (loading && list) heightBefore = list.scrollHeight;
    else if (!loading && list && heightBefore) {
      const previous = heightBefore;
      heightBefore = 0;
      queueMicrotask(() => { if (list) list.scrollTop += list.scrollHeight - previous; });
    }
  }));

  const onScroll = () => {
    if (!list) return;
    stuck = nearBottom();
    measure();
    if (list.scrollTop < LOAD_OLDER_PX && hasMoreHistory()) void loadOlder();
    if (nearBottom() && unseen() > 0) {
      setUnseen(0);
      readDisplayed();
    }
  };

  const jumpTo = (messageId: string) => {
    const target = list?.querySelector<HTMLElement>(`[data-message-id="${CSS.escape(messageId)}"]`);
    if (!target) {
      pushToast({ kind: 'info', title: t('That message is further up'), text: t('Scroll up to load older messages.') });
      return;
    }
    target.scrollIntoView({ block: 'center', behavior: 'smooth' });
    target.classList.add('flash');
    setTimeout(() => target.classList.remove('flash'), 1600);
  };

  const reply = (message: Message) => setReplyingTo(message);

  // A search result was opened: scroll to the message once it is there.
  createEffect(() => {
    const target = revealTarget();
    if (!target) return;
    queueMicrotask(() => { jumpTo(target); setRevealTarget(null); });
  });

  const typingLine = createMemo(() => {
    const channel = activeChannel();
    if (!channel) return '';
    const names = typingNames(channel.id, now());
    if (names.length === 0) return '';
    if (names.length === 1) return t('{name} is typing…', { name: names[0] });
    if (names.length === 2) return t('{first} and {second} are typing…', { first: names[0], second: names[1] });
    return t('Several people are typing…');
  });

  // Dropping files anywhere on the chat attaches them.
  const hasFiles = (event: DragEvent) => Array.from(event.dataTransfer?.types ?? []).includes('Files');
  const onDragEnter = (event: DragEvent) => { if (hasFiles(event)) { dragDepth++; setDragging(true); } };
  const onDragLeave = () => { dragDepth = Math.max(0, dragDepth - 1); if (dragDepth === 0) setDragging(false); };
  const onDragOver = (event: DragEvent) => { if (hasFiles(event)) event.preventDefault(); };
  const onDrop = (event: DragEvent) => {
    event.preventDefault();
    dragDepth = 0;
    setDragging(false);
    const files = Array.from(event.dataTransfer?.files ?? []);
    if (files.length > 0) void attachFiles(files);
  };
  // The jump button sits above the composer by the composer's real height (reply bar, attachments, long text).
  onMount(() => {
    const main = root;
    const composer = main?.querySelector<HTMLElement>('.composer-area');
    if (!main || !composer) return;
    const measureComposer = () => main.style.setProperty('--composer-h', `${composer.offsetHeight}px`);
    measureComposer();
    if (typeof ResizeObserver === 'undefined') return;
    const observer = new ResizeObserver(measureComposer);
    observer.observe(composer);
    onCleanup(() => observer.disconnect());
  });

  onMount(() => {
    const onMediaLoad = () => { if (stuck) toBottom(); };
    list?.addEventListener('load', onMediaLoad, true);
    onCleanup(() => list?.removeEventListener('load', onMediaLoad, true));
  });

  // A drop outside the chat must not navigate the window to the file.
  onMount(() => {
    const block = (event: DragEvent) => { if (hasFiles(event)) event.preventDefault(); };
    window.addEventListener('dragover', block);
    window.addEventListener('drop', block);
    onCleanup(() => { window.removeEventListener('dragover', block); window.removeEventListener('drop', block); });
  });

  return (
    <main class="main chat" ref={root} onDragEnter={onDragEnter} onDragLeave={onDragLeave} onDragOver={onDragOver} onDrop={onDrop}>
      <div class="mhead">
        <Icon name="hash" size="lg" class="t3" />
        <h3 title={activeChannel()?.topic ?? undefined} style={{ 'font-size': '18px' }}>{activeChannel()?.name ?? t('select-channel')}</h3>
        <Show when={activeChannel()?.topic}>
          <span class="vsep topic-separator" style={{ height: '20px', 'align-self': 'center' }} />
          <span class="t2 fs13 trunc grow channel-topic" title={activeChannel()?.topic ?? undefined}>{activeChannel()?.topic}</span>
        </Show>
        <Show when={!activeChannel()?.topic}><span class="grow" /></Show>
        <Show when={activeChannel()?.id} keyed>{id => <ChannelGallery channelId={id} />}</Show>
        <SearchBox />
      </div>

      <div class="message-list" ref={list} onScroll={onScroll} role="log" aria-live="polite" aria-label={t('Messages')}>
        <Show when={loadingOlder()}><div class="row center g8 t3 fs12" style={{ padding: '8px' }}><span class="spin mini" />{t('Loading older messages…')}</div></Show>
        <Show when={chatLoading() && messages().length === 0}><Skeleton /></Show>
        <Show when={!chatLoading() && messages().length === 0}>
          <div class="col center g12 empty-chat">
            <FinchBird size={150} />
            <h3 style={{ 'font-size': '20px' }}>{t('Welcome to #{channel}!', { channel: activeChannel()?.name ?? '' })}</h3>
            <span class="t2 fs13">{t('This is the start of the conversation. Say hello — someone is always listening.')}</span>
          </div>
        </Show>
        <For each={ids()}>
          {(id, index) => {
            const message = () => byId().get(id);
            const info = createMemo(() => {
              const current = message();
              return current ? rowInfo(messages()[index() - 1], current, divider(), today()) : null;
            });
            return (
              <Show when={message()}>
                {(current) => (
                  <>
                    <Show when={info()?.day}>{(label) => <div class="daysep">{label()}</div>}</Show>
                    <Show when={info()?.divider}><div class="daysep new">{t('New messages')}</div></Show>
                    <MessageItem message={current()} compact={info()?.compact ?? false} enter={entering().get(id)} onReply={reply} onJump={jumpTo} />
                  </>
                )}
              </Show>
            );
          }}
        </For>
      </div>

      <Show when={away()}>
        <div class="jump-wrap">
          <Button size="sm" variant="primary" icon="down" onClick={jumpToLatest}>
            {unseen() > 0 ? plural(unseen(), { one: '{count} new', other: '{count} new' }) : t('Jump to latest')}
          </Button>
        </div>
      </Show>

      <div class="typing" aria-live="polite">
        <Show when={typingLine()}><i /><i /><i />{typingLine()}</Show>
      </div>
      <Composer />

      <Show when={dragging()}>
        <div class="drop-overlay" aria-hidden="true">
          <Icon name="clip" size="xl" />
          <strong>{t('Drop files to attach')}</strong>
          <span class="t2 fs13">{t('Up to 10 files, 10 MB each')}</span>
        </div>
      </Show>
    </main>
  );
}
