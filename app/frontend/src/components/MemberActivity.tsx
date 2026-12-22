import { createMemo, createResource, createSignal, For, Show } from 'solid-js';
import { formatDuration, formatNumber, t } from '../i18n';
import { describeError } from '../i18n/errors';
import { api } from '../services/api';
import type { ActivityPeriod, MemberActivitySummary } from '../types';
import { activeChannel, replyingTo, sendMessage } from '../stores/chatStore';
import { Button } from '../ui';

const periods = [
  { value: '7', label: '7 days' },
  { value: '30', label: '30 days' },
  { value: 'all', label: 'All time' },
  { value: 'year', label: 'Finch Recap' },
] as const;

const metrics = [
  { label: 'Time online', value: (member: MemberActivitySummary) => formatDuration(member.online_seconds) },
  { label: 'Time in voice', value: (member: MemberActivitySummary) => formatDuration(member.voice_seconds) },
  { label: 'Messages', value: (member: MemberActivitySummary) => formatNumber(member.message_count) },
] as const;

export function MemberActivity(props: { onClose: () => void }) {
  const [period, setPeriod] = createSignal<ActivityPeriod>('7');
  const [selectedId, setSelectedId] = createSignal<string>();
  const [response, { refetch }] = createResource(period, async (days) => {
    try {
      return { members: await api.memberActivity(days) };
    } catch (error) {
      return { error: describeError(error) };
    }
  });
  const members = () => response()?.members ?? [];
  const selected = createMemo(() => period() === 'year' ? members()[0] : members().find((member) => member.user_id === selectedId()));
  const recapLines = (member: MemberActivitySummary) => {
    const recap = member.recap;
    if (!recap) return [];
    return [
      recap.favorite_channel && t('Favorite voice channel · {name}', { name: recap.favorite_channel }),
      recap.companion && t('Most time together · {name}', { name: recap.companion }),
      recap.busiest_day && t('Most time online · {day}', { day: recap.busiest_day }),
    ].filter((line): line is string => !!line);
  };
  function share(member: MemberActivitySummary) {
    if (!member.recap || replyingTo() || activeChannel()?.channel_type !== 'text') return;
    const lines = metrics.map((metric) => t(metric.label) + ' · ' + metric.value(member));
    void sendMessage(['❄ **Finch Recap ' + member.recap.year + '**', ...lines, ...recapLines(member)].join('\n'));
    props.onClose();
  }

  return (
      <div class="col g12">
        <div class="row wrap g8" role="group" aria-label={t('Activity period')}>
          <For each={periods}>{(item) => (
            <Button size="sm" variant={period() === item.value ? 'primary' : 'secondary'}
              aria-pressed={period() === item.value} onClick={() => setPeriod(item.value)}>
              {t(item.label)}
            </Button>
          )}</For>
        </div>
        <p class="fs12 t3">{t('Online and voice time are tracked from the server update. Periods use UTC.')}</p>
        <Show when={response.loading}><p class="t2" role="status">{t('Loading activity…')}</p></Show>
        <Show when={!response.loading}>
          <Show when={response()?.error} fallback={
            <Show when={members().length} fallback={<p class="t2">{t('No members to show.')}</p>}>
              <Show when={period() !== 'year'}>
              <div class="member-activity-table">
                <table>
                  <thead><tr>
                    <th scope="col">{t('Member')}</th>
                    <For each={metrics}>{(metric) => <th scope="col">{t(metric.label)}</th>}</For>
                  </tr></thead>
                  <tbody>
                    <For each={members()}>{(member) => (
                      <tr>
                        <th scope="row"><Button size="sm" variant="ghost" aria-pressed={selectedId() === member.user_id}
                          onClick={() => setSelectedId(member.user_id)}>{member.display_name}</Button></th>
                        <For each={metrics}>{(metric) => <td>{metric.value(member)}</td>}</For>
                      </tr>
                    )}</For>
                  </tbody>
                </table>
              </div>
              </Show>
              <Show when={selected()}>{(member) => (
                <section class="member-activity-card" aria-label={t('Member activity')}>
                  <div class="row wrap g8"><strong>{member().display_name}</strong><span class="fs12 t3">@{member().username}</span></div>
                  <dl>
                    <For each={metrics}>{(metric) => <div><dt class="fs12 t3">{t(metric.label)}</dt><dd>{metric.value(member())}</dd></div>}</For>
                  </dl>
                  <Show when={member().games?.length}>
                    <div class="member-games col g8">
                      <strong>{t('Top 10 games')}</strong>
                      <For each={member().games}>{(entry) => (
                        <div class="row g12 between">
                          <span class="trunc" title={entry.game}>{entry.game}</span>
                          <span class="t2">{formatDuration(entry.seconds)}</span>
                        </div>
                      )}</For>
                    </div>
                  </Show>
                  <Show when={member().recap}>{(recap) => (
                    <div class="recap-details col g8">
                      <strong>❄ Finch Recap {recap().year}</strong>
                      <For each={recapLines(member())}>{(line) => <span>{line}</span>}</For>
                      <Show when={activeChannel()?.channel_type === 'text' && !replyingTo()}
                        fallback={<span class="fs12">{t('Open a text channel to share your recap.')}</span>}>
                        <Button variant="primary" onClick={() => share(member())}>
                          {t('Share in #{channel}', { channel: activeChannel()?.name ?? '' })}
                        </Button>
                      </Show>
                    </div>
                  )}</Show>
                </section>
              )}</Show>
            </Show>
          }>{(error) => (
            <div class="row wrap g8" role="alert">
              <span>{t('Could not load activity: {error}', { error: error() })}</span>
              <Button size="sm" variant="secondary" onClick={() => void refetch()}>{t('Retry')}</Button>
            </div>
          )}</Show>
        </Show>
      </div>
  );
}
