import { For, Show } from 'solid-js';
import { answerRing, cancelRing, incomingRing, outgoingRings, personName } from '../../stores/ringStore';
import { channels } from '../../stores/chatStore';
import { knownUsers } from '../../stores/sessionStore';
import { Avatar, Button } from '../../ui';
import { t } from '../../i18n';

/** The call that rings me, and the people I am ringing: above everything, at the top of the window. */
export function RingCards() {
  const roomName = (channelId: string) => channels().find((channel) => channel.id === channelId)?.name ?? '';
  const picture = (userId: string) => knownUsers().find((user) => user.id === userId)?.avatar_url;
  return (
    <Show when={incomingRing() || outgoingRings().length > 0}>
      <div class="ring-stack" role="region" aria-label={t('Calls')}>
        <Show when={incomingRing()} keyed>{(call) => (
          <div class="ring-card incoming" role="alert">
            <span class="ring-avatar"><Avatar name={call.from_name} id={call.from_user_id} src={picture(call.from_user_id)} size={56} /></span>
            <div class="col grow ring-text">
              <strong class="trunc">{call.from_name}</strong>
              <span class="t2 fs13 trunc">{t('is calling you to {room}', { room: roomName(call.channel_id) })}</span>
            </div>
            <div class="row g8">
              <Button variant="primary" icon="phones" onClick={() => void answerRing(true)}>{t('Answer')}</Button>
              <Button variant="danger" iconOnly icon="hangup" label={t('Decline')} onClick={() => void answerRing(false)} />
            </div>
          </div>
        )}</Show>
        <For each={outgoingRings()}>{(ring) => (
          <div class="ring-card" role="status">
            <span class="ring-avatar"><Avatar name={personName(ring.user_id)} id={ring.user_id} src={picture(ring.user_id)} size={40} /></span>
            <div class="col grow ring-text">
              <strong class="trunc">{personName(ring.user_id)}</strong>
              <span class="t2 fs13">{t('Ringing…')}</span>
            </div>
            <Button size="sm" variant="danger" icon="hangup" onClick={() => void cancelRing(ring.ring_id)}>{t('Hang up')}</Button>
          </div>
        )}</For>
      </div>
    </Show>
  );
}
