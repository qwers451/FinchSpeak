import { createMemo, createSignal, For, Index, onCleanup, onMount, Show } from 'solid-js';
import { ChevronLeft, ChevronRight } from 'lucide-solid';
import { locale, t } from '../i18n';
import { api } from '../services/api';
import { currentUser } from '../stores/authStore';
import type { WinterTreeState } from '../types';
import { Modal } from '../ui';
import './WinterTree.css';

const styles = {
  gold: ['Golden bauble', '#ffcf63', '#c77532'],
  berry: ['Berry bauble', '#ff7b78', '#ae284d'],
  ice: ['Ice bauble', '#b6eaff', '#467ad1'],
  mint: ['Mint bauble', '#85f2ca', '#0b9389'],
  star: ['Star', '#ffdd83', '#dc8835'],
  bell: ['Bell', '#fff1be', '#dd9554'],
};
type Style = keyof typeof styles;
type Ornament = WinterTreeState['ornaments'][number];

function Toy(props: { style: string }) {
  const palette = () => styles[props.style as Style] ?? styles.gold;
  return (
    <svg viewBox="0 0 40 44" aria-hidden="true" fill={palette()[1]}>
      <path d="M17 10V6a3 3 0 0 1 6 0v4" stroke="#ffe0a2" stroke-width="2" fill="none" />
      <Show when={props.style === 'star'}>
        <path d="M20 6 26 17 39 19 29 28 32 41 20 35 8 41 11 28 1 19 14 17Z" />
        <path fill={palette()[2]} d="M20 24 20 6 26 17ZM20 24 39 19 29 28ZM20 24 32 41 20 35ZM20 24 8 41 11 28ZM20 24 1 19 14 17Z" />
      </Show>
      <Show when={props.style === 'bell'}>
        <circle cx="20" cy="35" r="5" fill="#fd9c57" />
        <path d="M4 35Q10 29 10 20A10 10 0 0 1 30 20Q30 29 36 35Z" />
        <path fill={palette()[2]} d="M20 10Q27 13 25 24L24 30H8L4 35H36Q30 29 30 20Q30 10 20 10" />
        <path d="M14 22Q14 17 17 16" stroke="white" fill="none" stroke-width="3" stroke-linecap="round" />
      </Show>
      <Show when={props.style !== 'star' && props.style !== 'bell'}>
        <rect x="15" y="7" width="10" height="7" rx="2" fill="#ffda91" />
        <circle cx="20" cy="26" r="15" fill={palette()[2]} />
        <circle cx="17.5" cy="23.5" r="12.5" />
        <path d="M6 24Q20 36 34 24M7 29Q20 40 33 29" stroke="#fff4cc" stroke-width="1.6" fill="none" />
        <ellipse cx="14" cy="19" rx="4" ry="2.5" transform="rotate(-40 14 19)" fill="white" opacity=".85" />
      </Show>
    </svg>
  );
}

// Spread the first few ornaments across the whole tree, leaving space for touch targets.
const places = [
  [240, 197], [214, 143], [292, 249], [188, 249], [266, 143],
  [240, 301], [136, 301], [344, 301], [188, 197], [292, 197],
  [240, 91], [240, 249], [188, 301], [292, 301],
];

function Evergreen() {
  return (
    <svg class="winter-landscape" viewBox="0 0 480 366" aria-hidden="true">
      <path fill="#ffe6aa" d="M86 34a26 26 0 1 0 21 41A31 31 0 0 1 86 34" />
      <path fill="#365475" d="M0 184 76 129 118 159 158 142 288 181 385 97 480 170V366H0Z" />
      <path fill="#45678a" d="m335 142 50-45 38 29-34-12-9 13-6-5Z M42 154l34-25 42 30-45-18Z" />
      <path fill="#213f55" d="M0 161Q145 262 300 214T480 160V366H0Z" />
      <For each={[0, 25, 55, 80, 104, 366, 392, 423, 447, 475]}>{(x, i) =>
        <path transform={`translate(${x} 314) scale(${1 + (i() * 7 % 5) / 5})`} fill="#122f43"
          d="M0-94 -17-54 -10-57 -24-27 -16-31 -32 0H32L16-31 24-27 10-57 17-54Z" />
      }</For>
      <path fill="#81a4bb" d="M0 283Q109 275 245 314T480 282V366H0Z" />
      <path fill="#c6dfec" d="M0 320Q145 360 295 314T480 307V366H0Z" />
      <ellipse cx="240" cy="341" rx="122" ry="12" fill="#94b7cb" />
      <For each={Array.from({ length: 68 }, (_, i) => i)}>{i =>
        <circle cx={(i * 193) % 479} cy={(i * i * 23 + 13) % 321} r={i % 3 + .6} fill="white" opacity={.3 + i % 4 * .15} />
      }</For>
      <rect x="226" y="305" width="28" height="38" rx="5" fill="#68473f" />
      <For each={[5, 4, 3, 2, 1]}>{n =>
        <g transform={`translate(240 ${n * 52 + 67}) scale(${.18 + .17 * n} ${.68 + .09 * n})`}>
          <path fill="#073b3d" d="M0-112Q-76-24-156-8L-128-7 -150 5Q-119 15-89 5L-97 15Q-45 13-26 5L0 22 26 5Q45 13 97 15L89 5Q119 15 150 5L128-7 156-8Q76-24 0-112Z" />
          <path fill={n % 2 ? '#106052' : '#167263'} d="M0-112Q-79-27-156-8Q-123 1-87-15L-105-3Q-70 2-38-16L-52-5Q-18-8 0 5 18-8 52-5L38-16Q70 2 105-3L87-15Q123 1 156-8Q79-27 0-112Z" />
          <path fill="#73bcaa" opacity=".55" d="M-156-8Q-85-31-54-60L-85-24 -75-31Q-96-11-156-8M48-57Q104-21 156-8L112-10 120-7Q66-19 48-57" />
          <path d="M-117-25Q-69-5 0-37Q59-58 117-25" stroke="#d59d57" fill="none" stroke-width="2" />
          <path class="winter-lights" d="M-117-25Q-69-5 0-37Q59-58 117-25" stroke="#ffdf91" fill="none" stroke-width="6" stroke-dasharray="0 26" stroke-linecap="round" />
        </g>
      }</For>
      <path class="winter-lights" fill="#ffcf77" d="M240 7 246 25 265 25 250 37 256 56 240 45 224 56 230 37 215 25 234 25Z" />
      <path fill="#fff5be" d="M240 7V33L215 25H234ZM240 33 256 56 240 45 224 56Z" />
    </svg>
  );
}

// The date is a server UTC day, including for members in other time zones.
function attribution(item: Ornament) {
  const date = new Date(item.day * 86400000).toLocaleDateString(locale(), {
    day: 'numeric', month: 'short', timeZone: 'utc',
  });
  return `${item.display_name} · ${date}`;
}

export function WinterTree(props: { onClose: () => void }) {
  const [tree, setTree] = createSignal<WinterTreeState>();
  const [choice, setChoice] = createSignal<Style>('gold');
  const [page, setPage] = createSignal(0);
  const [selected, setSelected] = createSignal<number>();
  const [saving, setSaving] = createSignal(false);
  const [error, setError] = createSignal('');
  const mine = (item: Ornament) => item.user_id === currentUser()?.id && item.day === tree()?.today;
  const ornaments = createMemo(() => [...(tree()?.ornaments ?? [])].sort((a, b) =>
    b.day - a.day || Number(mine(b)) - Number(mine(a))));
  const pages = () => Math.ceil(ornaments().length / places.length);
  const items = createMemo(() => ornaments().slice(page() * places.length, (page() + 1) * places.length));
  const detail = () => items()[selected() ?? -1];
  let pending = false;
  let revision = 0;
  let scene!: HTMLDivElement;

  async function load() {
    if (pending || saving()) return;
    const request = ++revision;
    pending = true;
    try {
      const data = await api.winterTree();
      if (request !== revision) return;
      setTree(data);
      if (page() >= pages()) setPage(0);
      setError('');
    } catch {
      if (request === revision) setError('Could not load the tree.');
    } finally {
      pending = false;
    }
  }

  onMount(() => {
    void load();
    const refresh = () => { if (!document.hidden) void load(); };
    const timer = setInterval(refresh, 30000);
    document.addEventListener('visibilitychange', refresh);
    onCleanup(() => {
      revision++;
      clearInterval(timer);
      document.removeEventListener('visibilitychange', refresh);
    });
  });

  async function hang() {
    if (saving() || ornaments().some(mine)) return;
    const request = ++revision;
    setSaving(true);
    setError('');
    try {
      const data = await api.decorateTree(choice());
      if (request !== revision) return;
      setTree(data);
      setPage(0);
      setSelected(0);
      scene.focus();
    } catch {
      if (request === revision) setError('Could not hang the ornament. Try again.');
    } finally {
      setSaving(false);
    }
  }

  function turn(direction: number) {
    setPage((page() + direction + pages()) % pages());
    setSelected(undefined);
  }

  return (
    <Modal open onClose={props.onClose} title={t('Winter tree')} width="clamp(320px, calc(131vh - 402px), 480px)">
      <div class="winter-tree">
        <div class="winter-scene" ref={scene} tabIndex={-1} data-autofocus="">
          <Evergreen />
          <Index each={items()}>{(item, i) =>
            <button type="button" class="winter-toy" aria-label={attribution(item())}
              style={{ left: places[i][0] / 480 * 100 + '%', top: places[i][1] / 366 * 100 + '%' }}
              onMouseEnter={() => setSelected(i)} onClick={() => setSelected(i)} onFocus={() => setSelected(i)}>
              <Toy style={item().style} />
            </button>
          }</Index>
        </div>
        <div class="winter-caption">
          <Show when={pages() > 1}>
            <button type="button" aria-label={t('Newer ornaments')} onClick={() => turn(-1)}><ChevronLeft size={18} /></button>
          </Show>
          <span role="status" dir="auto">{detail() ? attribution(detail()) : tree() ?
            t('Ornaments: {count}', { count: ornaments().length }) : error() ? '' : t('Loading tree…')}</span>
          <Show when={pages() > 1}>
            <small>{page() + 1} / {pages()}</small>
            <button type="button" aria-label={t('Older ornaments')} onClick={() => turn(1)}><ChevronRight size={18} /></button>
          </Show>
        </div>
        <Show when={error()}>
          <div class="winter-error" role="alert">{t(error())}
            <Show when={!tree()}><button type="button" onClick={() => void load()}>{t('Retry')}</button></Show>
          </div>
        </Show>
        <Show when={tree()}>
          <Show when={!ornaments().some(mine)} fallback={
            <p role="status">{t('Your ornament is up! Come back tomorrow to hang another.')}</p>
          }>
            <p>{t('Choose one ornament for today.')}</p>
            <div class="winter-tray" role="group" aria-label={t('Ornaments')}>
              <For each={Object.keys(styles) as Style[]}>{style =>
                <button type="button" aria-label={t(styles[style][0])} title={t(styles[style][0])}
                  aria-pressed={choice() === style} disabled={saving()} onClick={() => setChoice(style)}>
                  <Toy style={style} />
                </button>
              }</For>
            </div>
            <button type="button" class="winter-hang" disabled={saving()} onClick={() => void hang()}>
              {saving() ? t('Hanging…') : t('Hang ornament')}
            </button>
          </Show>
        </Show>
      </div>
    </Modal>
  );
}
