import { createEffect, createMemo, createSignal, For, on, onCleanup, Show } from 'solid-js';
import { t } from '../../i18n';
import { sendActivity, serverNow } from '../../stores/roomActivityStore';
import { voiceParticipants } from '../../stores/voiceStore';
import type { WheelState } from '../../types';
import { Button, Icon } from '../../ui';
import { prefersReducedMotion } from '../../ui/motion';

export const MAX_OPTIONS = 24;
const MAX_CHARS = 40;
const TURNS = 6;
const RADIUS = 100;

/** The turn (degrees) that brings the middle of segment `index` under the pointer at the top. */
export const restingAngle = (index: number, count: number): number => 360 - ((index + 0.5) * 360) / count;

const point = (degrees: number, radius = RADIUS) => {
  const angle = ((degrees - 90) * Math.PI) / 180;
  return `${(radius * Math.cos(angle)).toFixed(2)} ${(radius * Math.sin(angle)).toFixed(2)}`;
};
const color = (index: number, count: number) => `hsl(${Math.round((index * 360) / Math.max(count, 1) + 18)} 58% ${index % 2 ? 40 : 47}%)`;
const short = (text: string) => (text.length > 13 ? `${text.slice(0, 12)}…` : text);

export function WheelView(props: { state: WheelState }) {
  const [text, setText] = createSignal('');
  const [turning, setTurning] = createSignal(false);
  let wheel: SVGGElement | undefined;

  const options = () => props.state.options;
  const segments = createMemo(() => {
    const count = options().length;
    return options().map((option, index) => {
      const size = 360 / count;
      const path = count === 1 ? '' : `M0 0L${point(index * size)}A${RADIUS} ${RADIUS} 0 ${size > 180 ? 1 : 0} 1 ${point((index + 1) * size)}Z`;
      return { option, path, fill: color(index, count), angle: (index + 0.5) * size, label: short(option) };
    });
  });
  const winner = () => (props.state.spin && !turning() ? options()[props.state.spin.index] : undefined);

  // One animation per spin; someone who opens the window halfway sees the rest of it.
  createEffect(on(() => props.state.spin?.spin_id, () => {
    const spin = props.state.spin;
    if (!spin || !wheel) { setTurning(false); if (wheel) wheel.style.transform = ''; return; }
    const angle = restingAngle(spin.index, options().length);
    const elapsed = Math.max(0, serverNow() - spin.at_server_ms);
    const left = spin.duration_ms - elapsed;
    wheel.style.transform = `rotate(${angle}deg)`;
    setTurning(left > 0);
    if (left <= 0) return;
    const timer = setTimeout(() => setTurning(false), left);
    const animation = prefersReducedMotion() ? undefined : wheel.animate?.(
      [{ transform: 'rotate(0deg)' }, { transform: `rotate(${TURNS * 360 + angle}deg)` }],
      { duration: spin.duration_ms, easing: 'cubic-bezier(.12,.72,.1,1)' },
    );
    if (animation) {
      animation.currentTime = elapsed;
      animation.finished.catch(() => { /* cancelled with the window */ });
    }
    onCleanup(() => { clearTimeout(timer); animation?.cancel(); });
  }));

  const set = (next: string[]) => void sendActivity({ kind: 'wheel_set', options: next.slice(0, MAX_OPTIONS) });
  const add = (event: SubmitEvent) => {
    event.preventDefault();
    // Several options at once: one per line or separated by commas.
    const added = text().split(/[,;\n]/).map((item) => item.trim()).filter(Boolean);
    if (!added.length) return;
    setText('');
    set([...options(), ...added]);
  };
  const addPeople = () => {
    const names = [...new Set(voiceParticipants().map((person) => person.username))].filter((name) => !options().includes(name));
    if (names.length) set([...options(), ...names]);
  };

  return (
    <div class="wheel">
      <div class="wheel-stage">
        <span class="wheel-pointer" aria-hidden="true" />
        <svg viewBox="0 0 208 208" role="img" aria-label={t('Wheel of fortune')}>
          {/* The outer group moves the centre, so the disc turns about its own (0, 0). */}
          <g transform="translate(104 104)">
          <g ref={wheel} class="wheel-disc">
            <circle r={RADIUS} fill={options().length === 1 ? color(0, 1) : 'var(--bg-hover)'} />
            <For each={segments()}>{(segment) => (<>
              <path d={segment.path} fill={segment.fill} stroke="var(--bg-panel)" stroke-width="1" />
              <text transform={`rotate(${segment.angle}) translate(0 -${RADIUS - 8}) rotate(90)`} dominant-baseline="central" class="wheel-label">{segment.label}</text>
            </>)}</For>
          </g>
          <circle r="12" fill="var(--bg-panel)" stroke="var(--line)" stroke-width="2" />
          </g>
        </svg>
        <div class="wheel-result" role="status">
          <Show when={winner()} fallback={<span class="t3">{turning() ? t('The wheel is turning…') : t('Add options and spin')}</span>}>
            {(name) => <strong title={name()}>{name()}</strong>}
          </Show>
        </div>
      </div>
      <div class="wheel-side">
        <form class="row g8" onSubmit={add}>
          <input class="input grow" type="text" maxLength={MAX_CHARS * 4} placeholder={t('An option, or several with commas')} aria-label={t('New option')} value={text()} disabled={turning()} onInput={(event) => setText(event.currentTarget.value)} />
          <Button type="submit" variant="secondary" iconOnly icon="plus" label={t('Add')} disabled={turning() || !text().trim() || options().length >= MAX_OPTIONS} />
        </form>
        <ul class="wheel-options" aria-label={t('Options')}>
          <For each={options()} fallback={<li class="t3 fs13">{t('No options yet')}</li>}>{(option, index) => (
            <li>
              <span class="wheel-dot" style={{ background: color(index(), options().length) }} aria-hidden="true" />
              <span class="grow trunc fs13" title={option}>{option}</span>
              <button type="button" class="wheel-remove" aria-label={t('Remove {name}', { name: option })} disabled={turning()} onClick={() => set(options().filter((_, i) => i !== index()))}><Icon name="x" size="sm" /></button>
            </li>
          )}</For>
        </ul>
        <div class="activity-actions">
          <Button size="sm" variant="secondary" icon="users" disabled={turning()} onClick={addPeople}>{t('Everyone in the room')}</Button>
          <Show when={winner() && options().length > 1}>
            <Button size="sm" variant="ghost" onClick={() => set(options().filter((_, i) => i !== props.state.spin?.index))}>{t('Remove the winner')}</Button>
          </Show>
        </div>
        <Button variant="primary" block disabled={turning() || options().length < 2} onClick={() => void sendActivity({ kind: 'wheel_spin' })}>{t('Spin')}</Button>
      </div>
    </div>
  );
}
