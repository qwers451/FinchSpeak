import { createEffect, createSignal, For, onCleanup, onMount, Show } from 'solid-js';
import { Portal } from 'solid-js/web';
import { locale, t } from '../../i18n';
import { api } from '../../services/api';
import { MAX_ATTACHMENT_BYTES } from '../../stores/attachmentStore';
import { canQueueMessage, channels, observeDelivery, sendPostcard } from '../../stores/chatStore';
import { currentUser } from '../../stores/authStore';
import { currentSessionGeneration, knownUsers, nativeSessionGeneration } from '../../stores/sessionStore';
import { activeVoiceChannel, voiceParticipants } from '../../stores/voiceStore';
import { Button, Modal } from '../../ui';
import { paintPostcard } from './postcardArt';
import './postcard.css';

export function Postcard() {
  const [open, setOpen] = createSignal(false);
  return <>
    <Button size="sm" variant="ghost" icon="image" aria-haspopup="dialog" class="postcard-entry"
      disabled={!voiceParticipants().length} title={t('New Year postcard')} label={t('New Year postcard')}
      onClick={() => setOpen(true)}><span>{t('Postcard')}</span></Button>
    <Show when={open()}><Portal><Preview close={() => setOpen(false)} /></Portal></Show>
  </>;
}

function Preview(props: { close: () => void }) {
  // Capture once. Changes to the room must never alter an approved preview.
  const now = new Date();
  const filename = 'finchspeak-' + now.toLocaleDateString('sv-SE') + '.png';
  const users = new Map(knownUsers().map(user => [user.id, user]));
  const me = currentUser();
  const generation = currentSessionGeneration();
  const nativeGeneration = nativeSessionGeneration();
  const room = activeVoiceChannel()!;
  const valid = () => currentSessionGeneration() === generation && nativeSessionGeneration() === nativeGeneration
    && currentUser()?.id === me?.id && activeVoiceChannel()?.id === room.id;
  createEffect(() => { if (!valid()) props.close(); });
  const people = new Map(voiceParticipants().map(p => [p.user_id, p.username]));
  if (me) {
    people.set(me.id, me.username);
    if (!users.has(me.id)) users.set(me.id, me);
  }
  const scene = {
    title: t('Happy New Year!'),
    room: room.name,
    date: now.toLocaleDateString(locale(), { dateStyle: 'long' }),
    guests: Array.from(people, ([id, username]) => {
      const user = users.get(id);
      return { id, name: user?.display_name || username, avatar: user?.avatar_url ?? (id === me?.id ? me.avatar_url : null) };
    }),
  };
  let canvas!: HTMLCanvasElement;
  let disposed = false;
  const [png, setPng] = createSignal<Blob>();
  const [target, setTarget] = createSignal('');
  const [error, setError] = createSignal('');
  const [sending, setSending] = createSignal(false);
  const [sent, setSent] = createSignal('');
  const destinations = () => channels().filter(channel => channel.channel_type === 'text');
  const selected = () => destinations().find(channel => channel.id === target());
  createEffect(() => { if (target() && !selected()) setTarget(''); });
  let pending: { id: string; channel: string; attachment: string } | undefined;
  let unsubscribe: (() => void) | undefined;
  onCleanup(() => { disposed = true; unsubscribe?.(); });
  onMount(() => {
    paintPostcard(canvas, scene).then(setPng).catch(() => setError(t('Could not create the postcard.')));
  });

  function save() {
    try {
      const link = document.createElement('a');
      link.download = filename;
      const url = URL.createObjectURL(png()!);
      setTimeout(() => URL.revokeObjectURL(url), 30000);
      link.href = url;
      link.click();
    } catch { setError(t('Could not save the postcard.')); }
  }

  async function send() {
    const file = png();
    const channel = selected();
    if (!file || !channel || sending() || sent()) return;
    if (pending?.channel !== channel.id && !canQueueMessage()) return;
    if (file.size > MAX_ATTACHMENT_BYTES) {
      setError(t('The postcard is too large to send. Save it locally.'));
      return;
    }
    setSending(true);
    setError('');
    try {
      if (pending?.channel !== channel.id) {
        const bytes = Array.from(new Uint8Array(await file.arrayBuffer()));
        if (disposed || !valid() || selected()?.id !== channel.id) throw Error();
        const info = await api.uploadFile(filename, 'image/png', bytes);
        if (disposed || !valid() || selected()?.id !== channel.id || !info?.id) throw Error();
        pending = { id: crypto.randomUUID(), channel: channel.id, attachment: info.id };
      }
      unsubscribe?.();
      unsubscribe = observeDelivery(pending.id, result => {
        if (disposed || !valid() || selected()?.id !== channel.id) return;
        setSending(false);
        if (result === 'confirmed') {
          setError('');
          setSent(t('Sent to #{channel}', { channel: channel.name }));
        } else setError(result === 'unknown' ? t('Delivery unconfirmed') : t('Could not send the postcard. Try again.'));
      });
      if (!sendPostcard(channel.id, pending.attachment, pending.id)) throw Error();
    } catch {
      setSending(false);
      setError(t('Could not send the postcard. Try again.'));
    }
  }

  return <Modal open focusClose onClose={props.close} title={t('New Year postcard')} width="min(730px, 100%)">
    <div class="postcard">
      <canvas ref={canvas} role="img" aria-label={[scene.title, scene.room, scene.date, ...scene.guests.map(g => g.name)].join(', ')} />
      <Show when={!png() && !error()}><span role="status">{t('Drawing the postcard…')}</span></Show>
      <Show when={error()}><span class="tr" role="alert">{error()}</span></Show>
      <div class="postcard-actions">
        <Button variant="secondary" disabled={!png()} onClick={save}>{t('Save PNG')}</Button>
        <Show when={!sent()} fallback={<span role="status">{sent()}</span>}>
          <select class="input" aria-label={t('Choose a text channel')} disabled={sending() || !destinations().length}
            onChange={event => setTarget(event.currentTarget.value)}>
            <option value="">{destinations().length ? t('Choose a text channel') : t('No text channels available')}</option>
            <For each={destinations()}>{channel => <option value={channel.id} selected={target() === channel.id}>#{channel.name}</option>}</For>
          </select>
          <Button variant="primary" icon="send" disabled={!png() || !selected()} loading={sending()} onClick={send}>{t('Send')}</Button>
        </Show>
      </div>
    </div>
  </Modal>;
}
