import { For, Match, Show, Switch } from 'solid-js';
import { t } from '../../i18n';
import { personName } from '../../stores/ringStore';
import { ACTIVITY_NAMES, activitiesAvailable, activityPanelOpen, roomActivity, sendActivity, setActivityPanelOpen } from '../../stores/roomActivityStore';
import { activeVoiceChannel } from '../../stores/voiceStore';
import type { ActivityKind, ChessState, MelodyState, WheelState } from '../../types';
import { Button, Modal } from '../../ui';
import { serverFeatures } from '../../stores/sessionStore';
import { DoubleGame, Twin } from './DoubleGame';
import type { DoubleView } from './doubleTypes';
import { ChessView } from './ChessView';
import { MelodyView } from './MelodyView';
import { WheelView } from './WheelView';

const CHOICES: { kind: ActivityKind; picture: string; text: string }[] = [
  { kind: 'chess', picture: '♞\uFE0E', text: 'A game for two; the rest of the room watches.' },
  { kind: 'double', picture: '', text: 'Spot the human behind a story or a private interview.' },
  { kind: 'wheel', picture: '◔', text: 'Let the wheel decide what to play or who goes for pizza.' },
  { kind: 'melody', picture: '♫', text: 'Recognise a track from the server library before the others.' },
];

/** The activity of the voice room: a choice of games, or the one that runs. */
export function ActivityWindow() {
  const kind = () => roomActivity()?.activity.kind;
  const state = <T,>(wanted: ActivityKind) => (kind() === wanted ? (roomActivity()!.activity as T) : undefined);
  const title = () => { const running = kind(); return running ? t(ACTIVITY_NAMES[running]) : t('Activities'); };
  return (
    <Modal open={activitiesAvailable() && !!activeVoiceChannel() && activityPanelOpen()} onClose={() => setActivityPanelOpen(false)} title={title()} width={kind() === 'melody' ? '520px' : '780px'}>
      <Show when={roomActivity()} fallback={
        <div class="activity-choices">
          <For each={CHOICES.filter(c => c.kind !== 'double' || serverFeatures().includes('double_game'))}>{(choice) => (
            <button type="button" class="activity-choice" onClick={() => void sendActivity({ kind: 'start', activity: choice.kind })}>
              <span class="activity-picture" aria-hidden="true">{choice.kind === 'double' ? <Twin /> : choice.picture}</span>
              <strong>{t(ACTIVITY_NAMES[choice.kind])}</strong>
              <span class="t2 fs13">{t(choice.text)}</span>
            </button>
          )}</For>
        </div>
      }>
        {(running) => (
          <div class="col g16">
            <Switch>
              <Match when={state<{ view: DoubleView }>('double')}>{game =>
                <DoubleGame view={game().view} id={running().activity_id} host={running().started_by} />
              }</Match>
              <Match when={state<ChessState>('chess')}>{(chess) => <ChessView state={chess()} />}</Match>
              <Match when={state<WheelState>('wheel')}>{(wheel) => <WheelView state={wheel()} />}</Match>
              <Match when={state<MelodyState>('melody')}>{(melody) => <MelodyView state={melody()} />}</Match>
            </Switch>
            <div class="activity-foot">
              <span class="t3 fs12 grow trunc">{t('Started by {name}', { name: personName(running().started_by) })}</span>
              <Button size="sm" variant="ghost" icon="x" onClick={() => void sendActivity({ kind: 'close' })}>{t('End for everyone')}</Button>
            </div>
          </div>
        )}
      </Show>
    </Modal>
  );
}
