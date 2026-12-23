import { createEffect, createMemo, createSignal, For, Index, Match, onCleanup, Show, Switch } from 'solid-js';
import { locale } from '../../i18n';
import { currentUser } from '../../stores/authStore';
import { personName } from '../../stores/ringStore';
import { sendActivity, serverNow } from '../../stores/roomActivityStore';
import { Avatar, Button } from '../../ui';
import { DoubleReveal } from './DoubleReveal';
import type { DoubleView, Persona, Send, Turn } from './doubleTypes';
import '../../styles/double.css';

const l = (ru: string, en: string) => locale() === 'ru' ? ru : en;

export function Twin(props: { style?: number }) {
  const eyes = ['M10 17h5m5 0h5','M10 18l2-2 2 2m6 0 2-2 2 2','M10 16l4 2m6 0 4-2','M11 16v3m10-3h3v3h-3z','M11 17h2m8 0h2'];
  return <svg class="twin" viewBox="0 0 44 44" aria-hidden="true" fill="none">
    <path d="M17 11H38V15H42V35H38V39H18L12 43V35H9V15H17Z" fill="var(--teal)" />
    <path d="M6 6H29V10H33V27H29V31H24V36L17 31H6V27H2V10H6Z" fill="var(--yellow)" stroke="var(--bg-panel)" stroke-width="2" />
    <path d={eyes[props.style ?? 0]} stroke="#262122" stroke-width="2.5" stroke-linecap="square" />
    <path d="M14 23h6" stroke="#262122" stroke-width="2" />
  </svg>;
}

function Lobby(p: { v: DoubleView; host: boolean; send: Send }) {
  const [persona, setPersona] = createSignal<Persona>(p.v.persona ?? { style: 0, wit: 2, length: 1, grammar: 3, note: '' });
  const [cool, setCool] = createSignal(false);
  let timer: ReturnType<typeof setTimeout>;
  onCleanup(() => clearTimeout(timer));
  const edit = (part: Partial<Persona>) => setPersona({ ...persona(), ...part });
  const min = () => p.v.interview ? 2 : 3;
  const styles = () => [l('Ироник','Dry wit'),l('Душа компании','Friendly'),l('Саркастичный','Sarcastic'),l('Абсурдист','Absurd'),l('Невозмутимый','Calm')];
  const knobs = ['wit', 'length', 'grammar'] as const;
  const labels = () => ({ wit: l('Юмор','Humour'), length: l('Многословность','Wordiness'), grammar: l('Грамотность','Grammar') });
  return <div class="dbl-lobby">
    <section>
      <div class="dbl-id"><Twin style={persona().style} /><div><small>{l('Твой двойник','Your double')}</small>
        <h3>{personName(currentUser()?.id ?? '')}.exe</h3></div></div>
      <fieldset disabled={!!p.v.persona}>
        <div class="dbl-chips"><For each={styles()}>{(style,i) =>
          <button aria-pressed={persona().style === i()} onClick={() => edit({ style:i() })}>{style}</button>
        }</For></div>
        <For each={knobs}>{key => <label class="dbl-range">{labels()[key]}
          <input type="range" min="0" max="4" value={persona()[key]} onInput={e => edit({ [key]:Number(e.currentTarget.value) })} />
        </label>}</For>
        <label class="dbl-note">{l('Особая примета','Signature style')} <small>{persona().note.length}/160</small>
          <textarea rows="2" maxlength="160" placeholder={l('пиши строчными и иногда говори «бро»','lowercase, sometimes say “bro”')}
            value={persona().note} onInput={e => edit({ note:e.currentTarget.value })} />
        </label>
        <Button size="sm" variant="secondary" disabled={cool()} onClick={() => {
          p.send('preview',{persona:persona()}); setCool(true); timer = setTimeout(() => setCool(false), 15100);
        }}>{l('Проверить двойника','Try my double')}</Button>
      </fieldset>
      <Show when={p.v.preview !== undefined}><p class="dbl-sample" role="status">{p.v.preview === null
        ? l('Печатает…','Typing…') : p.v.preview || l('Нет ответа. Проверьте лимит и подключение.','No reply. Check the quota and connection.')}</p></Show>
    </section>
    <section>
      <div class="dbl-chips modes"><For each={[false,true]}>{interview =>
        <button aria-pressed={interview === p.v.interview} disabled={!p.host}
          onClick={() => p.send('configure',{interview,rounds:p.v.rounds})}>
          {interview ? l('Допрос','Interview') : l('Испорченный телефон','Telephone')}</button>
      }</For></div>
      <p>{p.v.interview ? l('За 30 секунд задай до трёх вопросов. Кто на связи — человек или его двойник?', 'Ask up to three questions in 30 seconds. Human or double?')
        : l('Продолжай историю вместе с двойником. Из двух чужих фраз выбирай человеческую — она пойдёт дальше.', 'Continue a story with your double. Pick the human line from another pair to carry it forward.')}</p>
      <div class="dbl-row"><strong>{l('Раунды','Rounds')}</strong><div class="dbl-chips">
        <For each={[3,5,7]}>{rounds => <button disabled={!p.host} aria-pressed={p.v.rounds === rounds}
          onClick={() => p.send('configure',{ interview:p.v.interview, rounds })}>{rounds}</button>}</For>
      </div></div>
      <div class="dbl-row"><strong>{l('Готовы','Ready')} · {p.v.players.length}/12</strong><small>{l('от ','min ')}{min()}</small></div>
      <div class="dbl-roster"><For each={p.v.players}>{player =>
        <span title={personName(player.id)}><Avatar size={24} id={player.id} name={personName(player.id)} />{personName(player.id)}</span>
      }</For></div>
      <small>{l('Тексты игры и стиль двойника передаются ИИ сервера. Не добавляй личные данные. Для подключения открой «Администрирование → ИИ для игр».',
        'Game text and style go to the server’s AI provider. Leave out personal data. Configure it in Administration → Game AI.')}</small>
      <div class="dbl-actions">
        <Button variant={p.v.persona ? 'secondary':'primary'} onClick={() => p.v.persona ? p.send('leave') : p.send('ready',{persona:persona()})}>
          {p.v.persona ? l('Изменить','Edit') : l('Я готов','Ready')}</Button>
        <Show when={p.host}><Button variant="primary" disabled={!p.v.persona || p.v.players.length < min()}
          onClick={() => p.send('start')}>{l('Начать','Start')}</Button></Show>
      </div>
    </section>
  </div>;
}

function Compose(p: { hint: string; label: string; submit: (text: string) => void }) {
  const [draft,setDraft] = createSignal('');
  const submit = () => { if (draft().trim()) { p.submit(draft().trim()); setDraft(''); } };
  return <form class="dbl-compose" onSubmit={e => { e.preventDefault(); submit(); }}>
    <input maxlength="160" autocomplete="off" aria-label={p.hint} placeholder={p.hint}
      value={draft()} onInput={e => setDraft(e.currentTarget.value)} />
    <Button size="sm" variant="primary" type="submit" disabled={!draft().trim()}>{p.label}</Button>
  </form>;
}

function Chat(p: { turns: Turn[]; incoming?: boolean }) {
  let list!: HTMLDivElement;
  createEffect(() => {
    const rows = p.turns;
    if (rows.length) queueMicrotask(() => { list.scrollTop = list.scrollHeight; });
  });
  return <div ref={list} class="dbl-chat" role="log">
    <Index each={p.turns}>{turn => <>
      <p classList={{ mine: !p.incoming }}>{turn().question}</p>
      <Show when={turn().answer}><p classList={{ mine: p.incoming }}>{turn().answer}</p></Show>
    </>}</Index>
  </div>;
}

function Interview(p: { v: DoubleView; send: Send }) {
  const asked = () => p.v.turns ?? [];
  const incoming = () => p.v.incoming ?? [];
  const decided = () => p.v.guess != null;
  return <div class="dbl-interview">
    <section>
      <h3>{l('Твой допрос','Your interview')} · {asked().length}/3</h3>
      <Chat turns={asked()} />
      <Show when={!decided() && !p.v.failed && asked().length < 3 && (!asked().length || asked().at(-1)?.answer)}>
        <Compose hint={l('Спроси что-нибудь…','Ask something…')} label={l('Спросить','Ask')} submit={text => p.send('ask',{text})} />
      </Show>
      <Show when={p.v.failed}><small>{l('Ответ недоступен. Раунд пропущен.','Reply unavailable. Round skipped.')}</small></Show>
      <div class="dbl-actions"><For each={[false,true]}>{bot =>
        <button aria-pressed={p.v.guess===bot} disabled={decided() || !asked().some(t => t.answer) || p.v.failed}
          onClick={() => p.send('guess',{ bot })}>{bot ? l('Двойник','Double') : l('Человек','Human')}</button>
      }</For></div>
    </section>
    <section>
      <h3>{l('Тебя спрашивают','Incoming questions')}</h3>
      <Show when={incoming().length} fallback={<p class="dbl-wait">{l('Здесь появятся вопросы другого игрока.','Questions from another player will appear here.')}</p>}>
        <Chat turns={incoming()} incoming />
        <Show when={!incoming().at(-1)?.answer}>
          <Compose hint={l('Твой ответ…','Your reply…')} label={l('Ответить','Reply')}
            submit={text => p.send('reply',{text,index:incoming().length})} />
        </Show>
      </Show>
    </section>
  </div>;
}

export function DoubleGame(p: { view: DoubleView; host: string; id: string }) {
  const v = () => p.view;
  const host = () => p.host === currentUser()?.id;
  const send: Send = (kind,fields) => void sendActivity({ kind:'double',activity_id:p.id,round:v().round,action:{kind,...fields} });
  const [now,setNow] = createSignal(serverNow());
  createEffect(() => {
    if (!v().deadline) return;
    setNow(serverNow());
    const timer = setInterval(() => setNow(serverNow()),250);
    onCleanup(() => clearInterval(timer));
  });
  const left = createMemo(() => Math.max(0,Math.ceil((v().deadline - now())/1000)));
  const waiting = () => l('Готово! Ждём остальных…','Done! Waiting for the others…');
  return <div class="dbl">
    <Show when={v().deadline}>
      <div class="dbl-row"><strong>{v().round ? l('Раунд','Round')+' '+v().round+' / '+v().rounds : l('Завязка','Opening')}</strong>
        <b role="timer" classList={{ urgent:left()<=5 }}>0:{String(left()).padStart(2,'0')}</b></div>
    </Show>
    <Switch>
      <Match when={v().phase==='lobby'}><Lobby v={v()} host={host()} send={send} /></Match>
      <Match when={v().phase==='finished'}><DoubleReveal v={v()} host={host()} send={send} /></Match>
      <Match when={!v().players.some(player => player.id===currentUser()?.id)}>
        <p class="dbl-wait">{l('Игра идёт. Присоединяйся в следующей партии.','Game in progress. Join the next match.')}</p>
      </Match>
      <Match when={v().phase==='interview'}>
        <Show when={v().round} keyed>{_round => <Interview v={v()} send={send} />}</Show>
      </Match>
      <Match when={v().phase==='pick'}>
        <div class="dbl-turn">
          <h2>{l('Кто из них человек?', 'Which one is human?')}</h2><blockquote>{v().prompt}</blockquote>
          <Show when={v().options} fallback={<p>{l('Нет двух разных ответов. Эта пара пропускается.','No distinct pair. Skipping this vote.')}</p>}>
            <div class="dbl-pick"><Index each={v().options}>{(opt,i) =>
              <button aria-pressed={v().pick===i} disabled={v().pick!=null} onClick={() => send('pick',{index:i})}>
                <b>{i ? 'B' : 'A'}</b>{opt()}</button>
            }</Index></div>
          </Show>
        </div>
      </Match>
      <Match when={true}>
        <div class="dbl-turn"><Twin />
          <h2>{v().phase==='seed' ? l('Придумай странную ситуацию','Set up a strange situation') : l('Продолжи одной фразой','Add one line')}</h2>
          <Show when={v().prompt}><blockquote>{v().prompt}</blockquote></Show>
          <Show when={!v().sent} fallback={<p>{waiting()}</p>}>
            <Compose hint={l('Напиши до 160 символов…','Write up to 160 characters…')} label={l('Передать','Pass it on')} submit={text => send('write',{text})} />
          </Show>
        </div>
      </Match>
    </Switch>
  </div>;
}
