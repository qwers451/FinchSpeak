import { createEffect, createMemo, createSignal, For, on, onCleanup, onMount, Show } from 'solid-js';
import { api, type DirectMessage, type DirectThread } from '../services/api';
import { currentUser, nativeSessionGeneration, sessionGuard } from '../stores/sessionOwner';
import { knownUsers, serverFeatures } from '../stores/sessionStore';
import { directRequest, requestDirect } from '../stores/directStore';
import { Avatar, Button, Icon, Modal } from '../ui';
import { locale, t } from '../i18n';
import '../styles/direct.css';

export function DirectEntry() {
  // On a server or account change discard the complete dialog, drafts and pending responses.
  const session = () => serverFeatures().includes('direct_messages') && currentUser()?.id
    ? currentUser()!.id + ':' + nativeSessionGeneration() : null;
  return <Show when={session()} keyed>{_session => <Inbox owner={currentUser()!.id} />}</Show>;
}

function Inbox(props: { owner: string }) {
  const valid = sessionGuard();
  const [open, setOpen] = createSignal(false);
  const [peer, setPeer] = createSignal('');
  const [query, setQuery] = createSignal('');
  const [threads, setThreads] = createSignal<DirectThread[]>([]);
  const [failed, setFailed] = createSignal(false);
  const [drafts, setDrafts] = createSignal<Record<string, string>>({});
  const [pending, setPending] = createSignal<Record<string, boolean>>({});
  const [errors, setErrors] = createSignal<Record<string, boolean>>({});
  const retries = new Map<string, { text: string; nonce: string }>();
  const users = createMemo(() => knownUsers().filter(u => u.id !== props.owner));
  const lookup = createMemo(() => new Map(threads().map(item => [item.peer_id, item])));
  const unread = () => threads().reduce((count, item) => count + item.unread, 0);
  const people = createMemo(() => {
    const term = query().trim().toLowerCase();
    return users().filter(u => (u.display_name + ' ' + u.username).toLowerCase().includes(term))
      .sort((a, b) => (lookup().get(b.id)?.last_id ?? 0) - (lookup().get(a.id)?.last_id ?? 0)
        || (a.display_name || a.username).localeCompare(b.display_name || b.username, locale()));
  });
  const active = () => users().find(u => u.id === peer());
  let stopped = false;
  let updating = false;
  let again = false;
  async function refresh() {
    if (!valid() || stopped) return;
    if (updating) { again = true; return; }
    updating = true;
    try {
      const inbox = await api.directInbox(props.owner);
      if (!stopped && valid()) { setThreads(inbox); setFailed(false); }
    } catch { if (!stopped && valid()) setFailed(true); }
    finally {
      updating = false;
      if (again) { again = false; void refresh(); }
    }
  }
  onMount(() => {
    const onVisible = () => { if (!document.hidden) void refresh(); };
    onVisible();
    document.addEventListener('visibilitychange', onVisible);
    onCleanup(() => { stopped = true; document.removeEventListener('visibilitychange', onVisible); });
  });
  createEffect(() => {
    const timer = setInterval(() => { if (!document.hidden && !updating) void refresh(); }, open() ? 1800 : 8000);
    onCleanup(() => clearInterval(timer));
  });
  function show(id = '') {
    setQuery('');
    setPeer(id || threads().find(item => item.unread)?.peer_id || peer() || threads()[0]?.peer_id || '');
    setOpen(true);
    void refresh();
  }
  createEffect(() => {
    const action = directRequest();
    if (!action) return;
    requestDirect(null);
    if (action.valid() && valid()) show(action.peer);
  });

  async function send(id: string) {
    const text = drafts()[id]?.trim();
    if (!valid() || !text || pending()[id] || Array.from(text).length > 32000) return;
    const retry = retries.get(id);
    const nonce = retry?.text === text ? retry.nonce : crypto.randomUUID();
    retries.set(id, { text, nonce });
    setPending(prev => ({ ...prev, [id]: true }));
    setErrors(prev => ({ ...prev, [id]: false }));
    try {
      const sent = await api.directSend(props.owner, id, text, nonce);
      if (!valid() || stopped) return;
      retries.delete(id);
      setDrafts(prev => ({ ...prev, [id]: '' }));
      setThreads(prev => [{ peer_id: id, last_id: Math.max(sent.id, lookup().get(id)?.last_id ?? 0),
        unread: lookup().get(id)?.unread ?? 0 }, ...prev.filter(item => item.peer_id !== id)]);
      void refresh();
    } catch { if (valid() && !stopped) setErrors(prev => ({ ...prev, [id]: true })); }
    finally { if (!stopped) setPending(prev => ({ ...prev, [id]: false })); }
  }

  return <>
    <button type="button" class="dm-entry" onClick={() => show()} aria-haspopup="dialog">
      <Icon name="send" /><span class="grow trunc">{t('Direct messages')}</span>
      <Show when={unread()}><span class="dm-count" aria-label={t('Unread messages: {count}', { count: unread() })}>{unread()}</span></Show>
    </button>
    <Modal open={open()} onClose={() => setOpen(false)} title={t('Direct messages')} width="810px">
      <div class="dm-shell" classList={{ 'dm-selected': !!active() }}>
        <div class="dm-contacts">
          <input class="dm-search" type="search" aria-label={t('Find a member')} placeholder={t('Find a member')} value={query()} onInput={e => setQuery(e.currentTarget.value)} />
          <Show when={failed()}><button class="dm-link" onClick={() => void refresh()}>{t('Could not load conversations')} · {t('Retry')}</button></Show>
          <div class="dm-list">
            <For each={people()} fallback={<p class="t3 fs13">{t('No matching members')}</p>}>{u => {
              const name = () => u.display_name || u.username;
              return <button type="button" class="dm-contact" aria-pressed={u.id === peer()} onClick={() => setPeer(u.id)}>
                <Avatar name={name()} id={u.id} src={u.avatar_url} size={32} />
                <span class="col grow"><strong class="trunc fs13">{name()}</strong><span class="trunc t3 fs12">@{u.username}</span></span>
                <Show when={lookup().get(u.id)?.unread}>{n => <span class="dm-count">{n()}</span>}</Show>
              </button>;
            }}</For>
          </div>
        </div>
        <Show when={open() && active()?.id} keyed fallback={<div class="dm-empty t3">{t('Pick a member to start a conversation')}</div>}>
          {id => <div class="dm-chat">
            <div class="dm-title">
              <button class="dm-back" onClick={() => setPeer('')} aria-label={t('Direct messages')}>←</button>
              <strong class="trunc">{active()?.display_name || active()?.username}</strong>
              <span class="trunc fs12 t3">@{active()?.username}</span>
            </div>
            <History owner={props.owner} peer={id} thread={lookup().get(id)} refresh={refresh} />
            <Show when={errors()[id]}><div class="dm-error fs12" role="alert">{t('Could not send. Your draft is saved here.')}</div></Show>
            <form class="dm-compose" onSubmit={e => { e.preventDefault(); void send(id); }}>
              <textarea data-autofocus rows="2" maxLength={32000} readOnly={pending()[id]} value={drafts()[id] ?? ''}
                placeholder={t('Write to {name}', { name: active()?.display_name || active()?.username || '' })}
                aria-label={t('Write privately')}
                onInput={e => { const text = e.currentTarget.value; setDrafts(prev => ({ ...prev, [id]: text })); }}
                onKeyDown={e => { if (e.key === 'Enter' && !e.shiftKey && !e.isComposing) { e.preventDefault(); void send(id); } }} />
              <Button type="submit" variant="primary" iconOnly icon="send" label={t('Send privately')} disabled={!drafts()[id]?.trim() || pending()[id]} />
            </form>
          </div>}
        </Show>
      </div>
    </Modal>
  </>;
}

function History(props: { owner: string; peer: string; thread?: DirectThread; refresh(): Promise<void> }) {
  const [rows, setRows] = createSignal<DirectMessage[]>([]);
  const [more, setMore] = createSignal(false);
  const [loading, setLoading] = createSignal(false);
  const [error, setError] = createSignal(false);
  const [visible, setVisible] = createSignal(!document.hidden);
  const [bottom, setBottom] = createSignal(true);
  const valid = sessionGuard();
  let panel!: HTMLDivElement;
  let stopped = false;
  let loadAgain = false;
  let marked = 0;
  const onVisibility = () => setVisible(!document.hidden);
  document.addEventListener('visibilitychange', onVisibility);
  onCleanup(() => { stopped = true; document.removeEventListener('visibilitychange', onVisibility); });

  async function load(earlier = false) {
    if (stopped || !valid()) return;
    if (loading()) { if (!earlier) loadAgain = true; return; }
    const before = earlier ? rows()[0]?.id : undefined;
    setLoading(true);
    try {
      const data = await api.directHistory(props.owner, props.peer, before);
      if (stopped || !valid()) return;
      const previous = rows();
      const stick = !earlier && bottom();
      const height = panel.scrollHeight;
      const overlap = previous.length && data.some(m => m.id === previous[previous.length - 1].id);
      if (earlier || !overlap) setMore(data.length === 40);
      setRows(earlier ? [...data, ...previous] : overlap
        ? [...previous, ...data.filter(m => m.id > previous[previous.length - 1].id)] : data);
      setError(false);
      if (stick) panel.scrollTop = panel.scrollHeight;
      else if (earlier) panel.scrollTop += panel.scrollHeight - height;
    } catch { if (valid() && !stopped) setError(true); }
    finally {
      setLoading(false);
      if (loadAgain) { loadAgain = false; void load(); }
    }
  }
  createEffect(on([() => props.thread?.last_id ?? 0, visible], ([id, shown], previous) => {
    if (shown && (!previous || !previous[1] || (rows().at(-1)?.id ?? 0) < id)) void load();
  }));
  createEffect(() => {
    const id = rows().at(-1)?.id;
    if (!visible() || !bottom() || !id || !props.thread?.unread || id <= marked || !valid()) return;
    const previous = marked;
    marked = id;
    void api.directRead(props.owner, props.peer, id).then(props.refresh).catch(() => {
      if (marked === id) marked = previous;
    });
  });
  return <div ref={panel} class="dm-history" role="log" aria-live="polite"
    onScroll={() => setBottom(panel.scrollHeight - panel.clientHeight - panel.scrollTop < 28)}>
    <Show when={error()}><button class="dm-link" onClick={() => void load()}>{t('Could not load this chat')} · {t('Retry')}</button></Show>
    <Show when={more()}><button class="dm-link" disabled={loading()} onClick={() => void load(true)}>{t('Show earlier messages')}</button></Show>
    <Show when={!more()}><p class="dm-note">{t('Only the two of you can see this chat in FinchSpeak. Messages are stored on this server.')}</p></Show>
    <For each={rows()}>{m => <article class="dm-message" classList={{ mine: m.sender_id === props.owner }}>
      <div dir="auto">{m.body}</div>
      <time dateTime={new Date(m.created_at * 1000).toISOString()}>{new Date(m.created_at * 1000).toLocaleString(locale(), { day: 'numeric', month: 'short', hour: '2-digit', minute: '2-digit' })}</time>
    </article>}</For>
  </div>;
}
