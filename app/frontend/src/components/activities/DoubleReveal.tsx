import { createMemo, createSignal, For, Index, Show } from 'solid-js';
import { locale } from '../../i18n';
import { currentUser } from '../../stores/authStore';
import { personName } from '../../stores/ringStore';
import { Button, Avatar } from '../../ui';
import type { DoubleView, Send } from './doubleTypes';

const l = (ru: string, en: string) => locale() === 'ru' ? ru : en;
const result = (correct: boolean | null) => correct == null ? l('Без голоса','Skipped') :
  correct ? l('Угадано','Correct') : l('Подмена!','Fooled!');
const author = (id: string, bot: boolean) => personName(id) + (bot ? '.exe' : '');

export function DoubleReveal(p: { v: DoubleView; host: boolean; send: Send }) {
  const [page,setPage] = createSignal(0);
  const [revealed,setRevealed] = createSignal(0);
  const [all,setAll] = createSignal(false);
  const me = () => currentUser()?.id;
  const scores = createMemo(() => [...p.v.players].sort((a,b) => b.score!.points - a.score!.points));
  const count = () => p.v.interview ? p.v.chats?.length ?? 0 : p.v.stories?.length ?? 0;
  const story = () => p.v.stories?.[page()];
  const chat = () => p.v.chats?.[page()];
  const change = (index: number) => { setPage(index); setRevealed(0); setAll(false); };
  return <div class="dbl-finale">
    <section>
      <div class="dbl-row">
        <h3>{p.v.interview ? l('Мои допросы','My interviews') : l('Как всё было','Story replay')}</h3>
        <Show when={count()}><span>{page()+1} / {count()}</span></Show>
      </div>
      <Show when={count()} fallback={<p>{l('Переписки доступны только участникам.','Only players see their own interviews.')}</p>}>
        <Show when={page()+1} keyed>{_page => <div class="dbl-film">
          <Show when={story()}>{s => <>
            <small>{personName(s().author)}</small><blockquote>{s().seed}</blockquote>
            <Index each={s().steps}>{(step,i) => <article class="dbl-step" classList={{ shown: all() || revealed()>i }}>
              <p>{step().text}</p>
              <Show when={all() || revealed()>i} fallback={
                <Show when={revealed()===i}><button class="dbl-unmask" onClick={() => setRevealed(i+1)}>
                  {l('Раскрыть автора','Reveal author')} ↓</button></Show>}>
                <div class="dbl-by" classList={{ bot:step().bot }}>
                  <b>{author(step().author,step().bot)}</b>
                  <span>{step().bot ? l('ИИ','AI') : l('Человек','Human')} · {result(step().correct)}</span>
                </div>
                <Show when={step().other}><details><summary>{l('Второй вариант','Other answer')}</summary>{step().other}</details></Show>
                <Show when={step().author!==me() && p.v.players.some(player=>player.id===me())}>
                  <Show when={!p.v.vote} fallback={<Show when={p.v.vote?.[0]===page() && p.v.vote?.[1]===i}>
                    <small>♥ +75</small></Show>}>
                    <button class="dbl-unmask" onClick={() => p.send('vote',{story:page(),step:i})}>
                      ♥ {l('Лучшая реплика','Favourite line')} +75</button>
                  </Show>
                </Show>
              </Show>
            </article>}</Index>
          </>}</Show>
          <Show when={chat()}>{c => <>
            <For each={c().turns} fallback={<p>{l('Вопросов не было','No questions')}</p>}>{t =>
              <article class="dbl-step"><small>{t.question}</small><p>{t.answer || '…'}</p></article>}</For>
            <Show when={all()}><div class="dbl-by" classList={{bot:c().bot}}>
              <b>{author(c().author,c().bot)}</b><span>{c().bot ? l('ИИ','AI') : l('Человек','Human')} · {result(c().correct)}</span>
            </div></Show>
          </>}</Show>
        </div>}</Show>
        <div class="dbl-row">
          <Button variant="secondary" size="sm" disabled={page()===0} label={l('Назад','Back')} onClick={()=>change(page()-1)}>←</Button>
          <Button variant="ghost" size="sm" disabled={all()} onClick={()=>setAll(true)}>
            {p.v.interview ? l('Кто отвечал?','Who replied?') : l('Раскрыть всех','Reveal all')}</Button>
          <Button variant="secondary" size="sm" disabled={page()+1>=count()} label={l('Далее','Next')} onClick={()=>change(page()+1)}>→</Button>
        </div>
      </Show>
    </section>
    <aside>
      <h3>{l('Итоги партии','Final scores')}</h3>
      <Index each={scores()}>{(player,i) =>
        <div class="dbl-score"><strong>{i+1}</strong><Avatar id={player().id} name={personName(player().id)} size={24} />
          <div><b class="trunc">{personName(player().id)}</b>
            <small>✓ {player().score!.correct} · .exe {player().score!.fooled} · ♥ {player().score!.votes}</small>
          </div><strong>{player().score!.points}</strong></div>
      }</Index>
      <small>{l('✓ Угадал +100 · Три подряд +50 · Двойник обманул +100','✓ Correct +100 · Three in a row +50 · Double fooled +100')}</small>
      <Show when={p.v.failures}><small>{l('Без ответа ИИ','AI replies missed')} · {p.v.failures}</small></Show>
      <Show when={p.host}><Button variant="primary" size="sm" onClick={()=>p.send('again')}>{l('Сыграть ещё','Play again')}</Button></Show>
    </aside>
  </div>;
}
