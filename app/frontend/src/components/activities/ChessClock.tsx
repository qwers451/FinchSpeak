import { createEffect, createMemo, createSignal, For, onCleanup, Show } from 'solid-js';
import { t } from '../../i18n';
import { sendActivity, serverNow } from '../../stores/roomActivityStore';
import type { ChessClock, ChessColor } from '../../types';

const controls = ['0+0', '1+0', '3+0', '3+2', '5+0', '5+3', '10+0', '15+10'];
const label = (value: string) => value === '0+0' ? t('Unlimited') : value;

export function TimeControl(props: { clock: ChessClock; editable: boolean }) {
  const value = () => `${props.clock.base_seconds / 60}+${props.clock.increment_seconds}`;
  const change = (preset: string) => {
    const [minutes, increment_seconds] = preset.split('+').map(Number);
    void sendActivity({ kind: 'chess_time', base_seconds: minutes * 60, increment_seconds });
  };
  return (
    <div class="chess-time">
      <span>{t('Time control')}</span>
      <strong>{label(value())}</strong>
      <Show when={props.editable}>
        <div class="chess-presets" role="group" aria-label={t('Time control')}>
          <For each={controls}>{preset => (
            <button type="button" aria-pressed={value() === preset} aria-label={label(preset)}
              title={label(preset)} onClick={() => change(preset)}>
              {preset === '0+0' ? '∞' : preset}
            </button>
          )}</For>
        </div>
      </Show>
    </div>
  );
}

export function clockText(ms: number): string {
  const tenths = Math.ceil(Math.max(0, ms) / 100);
  if (tenths < 100) return '0:0' + (tenths / 10).toFixed(1);
  const seconds = Math.ceil(tenths / 10);
  return Math.floor(seconds / 60) + ':' + String(seconds % 60).padStart(2, '0');
}

export function PlayerTime(props: { clock: ChessClock; side: ChessColor; turn: ChessColor }) {
  const [ms, setMs] = createSignal(0);
  createEffect(() => {
    const { clock, side, turn } = props;
    const end = clock.deadline_ms;
    if (side !== turn || end == null) {
      setMs(side === 'white' ? clock.white_ms : clock.black_ms);
      return;
    }
    // Recompute from the absolute deadline, including after a background tab wakes up.
    let timer: ReturnType<typeof setTimeout>;
    const tick = () => {
      const left = Math.max(0, end - serverNow());
      setMs(left);
      const unit = left > 10000 ? 1000 : 100;
      if (left) timer = setTimeout(tick, left % unit || unit);
    };
    tick();
    onCleanup(() => clearTimeout(timer));
  });
  const urgent = createMemo(() => ms() <= 10000 && (props.clock.flagged === props.side
    || (props.clock.deadline_ms != null && props.side === props.turn)));
  return <span role="timer" data-side={props.side} class="chess-clock" classList={{ urgent: urgent() }}>{clockText(ms())}</span>;
}
