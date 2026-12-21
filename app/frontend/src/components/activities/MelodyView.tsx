import { createEffect, createSignal, For, on, onCleanup, Show } from 'solid-js';
import { t } from '../../i18n';
import { currentUser } from '../../stores/authStore';
import { musicVolume, setMusicVolume } from '../../stores/musicStore';
import { personName } from '../../stores/ringStore';
import { sendActivity, serverNow } from '../../stores/roomActivityStore';
import type { MelodyState } from '../../types';
import { Avatar, Button, Slider } from '../../ui';
import { Select } from '../../ui/Select';

const TICK_MS = 200;
const ROUND_CHOICES = ['5', '10', '15'] as const;

export function MelodyView(props: { state: MelodyState }) {
  const [rounds, setRounds] = createSignal<(typeof ROUND_CHOICES)[number]>('5');
  const [choice, setChoice] = createSignal<number | null>(null);
  const [now, setNow] = createSignal(serverNow());
  const timer = setInterval(() => setNow(serverNow()), TICK_MS);
  onCleanup(() => clearInterval(timer));

  const phase = () => props.state.phase;
  createEffect(on(phase, (next) => { if (next === 'countdown') setChoice(null); }));
  const mine = () => props.state.scores.find((score) => score.user_id === currentUser()?.id);
  /** What I answered; after reopening the window it is known again once the round is over. */
  const picked = () => mine()?.option ?? choice();
  const left = () => Math.min(props.state.phase_ms, Math.max(0, props.state.ends_at_server_ms - now()));
  const idle = () => phase() === 'lobby' || phase() === 'finished';

  const answer = (option: number) => {
    setChoice(option);
    void sendActivity({ kind: 'melody_answer', round: props.state.round, option });
  };

  const title = () => {
    switch (phase()) {
      case 'lobby': return t('Who knows the server library best?');
      case 'countdown': return t('Get ready…');
      case 'playing': return mine()?.answered ? t('Answer accepted, waiting for the others') : t('What is playing?');
      case 'reveal': return picked() === null ? t('Time is up') : picked() === props.state.correct ? t('Right!') : t('Not this time');
      case 'finished': return props.state.scores[0]?.points ? t('{name} won', { name: personName(props.state.scores[0].user_id) }) : t('Game over');
    }
  };

  return (
    <div class="melody">
      <div class="melody-head">
        <Show when={!idle()}><span class="tag violet">{t('Round {round} of {rounds}', { round: props.state.round, rounds: props.state.rounds })}</span></Show>
        <h3 role="status">{title()}</h3>
        <Show when={!idle()}>
          <div class="melody-time" aria-hidden="true"><span style={{ width: `${(left() / Math.max(1, props.state.phase_ms)) * 100}%` }} /></div>
        </Show>
      </div>

      <Show when={props.state.options.length > 0}>
        <div class="melody-options">
          <For each={props.state.options}>{(option, index) => (
            <button
              type="button"
              class="melody-option"
              classList={{ picked: picked() === index(), right: props.state.correct === index(), wrong: props.state.correct !== null && picked() === index() && props.state.correct !== index() }}
              disabled={phase() !== 'playing' || !!mine()?.answered || choice() !== null}
              onClick={() => answer(index())}
            >{option}</button>
          )}</For>
        </div>
      </Show>

      <Show when={props.state.scores.length > 0}>
        <ol class="melody-scores" aria-label={t('Scores')}>
          <For each={props.state.scores}>{(score, index) => (
            <li>
              <span class="t3 melody-place">{index() + 1}</span>
              <Avatar name={personName(score.user_id)} id={score.user_id} size={24} />
              <span class="grow trunc fs13">{personName(score.user_id)}</span>
              <Show when={phase() === 'playing' && score.answered}><span class="t3 fs12">{t('answered')}</span></Show>
              <strong>{score.points}</strong>
            </li>
          )}</For>
        </ol>
      </Show>

      <Show when={idle()}>
        <p class="t3 fs13">{t('A clip from the music library plays for everyone. Four answers, twenty seconds; the faster you are, the more points you get. The library needs at least 4 tracks.')}</p>
        <div class="row g8">
          <div class="field-narrow"><Select label={t('Rounds')} value={rounds()} options={ROUND_CHOICES.map((value) => ({ value, label: t('Rounds: {count}', { count: Number(value) }) }))} onChange={setRounds} /></div>
          <Button variant="primary" icon="play" onClick={() => void sendActivity({ kind: 'melody_start', rounds: Number(rounds()) })}>{phase() === 'finished' ? t('Play again') : t('Start the game')}</Button>
        </div>
      </Show>

      <div class="col g6">
        <span class="fs13">{t('Music volume')}</span>
        <Slider cool label={t('Music volume')} min={0} max={1} step={0.01} value={musicVolume()} onChange={(value) => void setMusicVolume(value)} />
      </div>
    </div>
  );
}
