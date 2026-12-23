import { createEffect, createSignal, For, on, onCleanup, onMount, Show } from 'solid-js';
import { api } from '../../services/api';
import { loadScreenSources, screenAudioSource, screenSources, startSharing } from '../../stores/screenStore';
import { soundExclusionFailed } from '../../stores/screenState';
import type { MonitorSource, ShareBitrate, WindowSource } from '../../types';
import { Button, Icon, Modal, Toggle } from '../../ui';
import { Select } from '../../ui/Select';
import { formatBitrate, t } from '../../i18n';

/** Windows names a monitor with a device path in front of DISPLAY1; people call it DISPLAY1. */
export const monitorName = (name: string) => name.replace(/^\\\\\.\\/, '');

type Picked = { kind: 'monitor' | 'window'; id: number; label: string; pid?: number };

const FPS_KEY = 'finchspeak.shareFps';
const SHARE_AUDIO_KEY = 'finchspeak.shareAudio';

/** The frame rate the sharer chose last time; 30 unless 60 was saved. */
function savedFps(): 30 | 60 {
  try {
    return localStorage.getItem(FPS_KEY) === '60' ? 60 : 30;
  } catch {
    return 30;
  }
}

/** Fixed bitrates; the named ones are the recommended trade-offs between motion and detail. */
const BITRATES: readonly { kbps: ShareBitrate; profile?: 'Smoothness' | 'Balance' | 'Quality' }[] = [
  { kbps: 2000 },
  { kbps: 4000, profile: 'Smoothness' },
  { kbps: 6000, profile: 'Balance' },
  { kbps: 8000, profile: 'Quality' },
  { kbps: 10000 },
  { kbps: 12000 },
];

/** How often a visible tile gets a fresh picture. */
const PREVIEW_REFRESH_MS = 1000;

/** This many failures in a row mean that the old picture no longer shows what would be shared. */
const PREVIEW_FAILURES = 2;

/** A live picture of a screen or window, refreshed about once a second while it is on screen. */
function SourceThumb(props: { kind: 'monitor' | 'window'; id: number; index: number; minimized?: boolean }) {
  // A minimized window has no picture to capture: it shows a placeholder and is not polled.
  if (props.minimized) {
    return (
      <div class="thumb source-thumb">
        <span class="source-placeholder minimized-placeholder">
          <Icon name="box" size="xl" class="t3" />
          <span class="t2 fs12">{t('Minimized')}</span>
        </span>
      </div>
    );
  }
  const [url, setUrl] = createSignal<string | null>(null);
  const [failed, setFailed] = createSignal(false);
  let alive = true;
  let timer: ReturnType<typeof setTimeout> | undefined;
  let tile: HTMLDivElement | undefined;
  let visible = true;
  let busy = false;
  let failures = 0;

  const refresh = async () => {
    if (busy || !visible) return;
    busy = true;
    clearTimeout(timer);
    try {
      const bytes = await api.captureThumbnail(props.kind, props.id, 320);
      if (!alive) return;
      const next = URL.createObjectURL(new Blob([bytes], { type: 'image/jpeg' }));
      const previous = url();
      setUrl(next);
      setFailed(false);
      failures = 0;
      if (previous) URL.revokeObjectURL(previous);
    } catch {
      if (alive && (!url() || ++failures >= PREVIEW_FAILURES)) {
        const previous = url();
        setUrl(null);
        setFailed(true);
        if (previous) URL.revokeObjectURL(previous);
      }
    }
    busy = false;
    if (alive && visible) timer = setTimeout(() => void refresh(), PREVIEW_REFRESH_MS);
  };
  // Tiles start one after the other so the first second does not capture everything at once.
  timer = setTimeout(() => void refresh(), props.index * 150);
  // Thirty windows must not be captured every second when six of them can be seen.
  const observer = typeof IntersectionObserver === 'undefined' ? null : new IntersectionObserver((entries) => {
    const shown = entries[entries.length - 1].isIntersecting;
    if (shown === visible) return;
    visible = shown;
    clearTimeout(timer);
    if (shown) timer = setTimeout(() => void refresh(), 100);
  }, { rootMargin: '80px' });
  onMount(() => { if (tile) observer?.observe(tile); });
  onCleanup(() => {
    alive = false;
    observer?.disconnect();
    clearTimeout(timer);
    const current = url();
    if (current) URL.revokeObjectURL(current);
  });

  return (
    <div class="thumb source-thumb" ref={tile}>
      <Show when={url()} fallback={<span class={`source-placeholder ${failed() ? 'thumb-fail' : 'skel pulse'}`}>{failed() ? t('No preview') : ''}</span>}>
        <img src={url()!} alt="" draggable={false} />
      </Show>
    </div>
  );
}

/** E1/E2: choose a screen or window with live previews, optionally with the system sound. */
export function SharePickerModal(props: { open: boolean; onClose: () => void }) {
  const [tab, setTab] = createSignal<'monitor' | 'window'>('monitor');
  const [picked, setPicked] = createSignal<Picked | null>(null);
  const [audioChoice, setAudioChoice] = createSignal<boolean>();
  const [loopbackSupported, setLoopbackSupported] = createSignal<boolean>();
  const excludesSelf = () => loopbackSupported() === true && !soundExclusionFailed() && screenAudioSource() !== 'device';
  // Sound that includes the voices of the room is never the default.
  const withAudio = () => loopbackSupported() === undefined ? audioChoice() : audioChoice() ?? excludesSelf();
  const [audioScope, setAudioScope] = createSignal<'system' | 'window'>('system');
  // Grant display capture only for this selection. Never persist the permission.
  const canShareGame = /Windows/i.test(navigator.userAgent);
  const [game, setGame] = createSignal(false);
  const [starting, setStarting] = createSignal(false);
  const [error, setError] = createSignal<string | null>(null);
  const [loading, setLoading] = createSignal(false);
  const [fps, setFps] = createSignal<30 | 60>(savedFps());
  const [bitrate, setBitrate] = createSignal<ShareBitrate>();
  const bitrateOptions = () => [
    { value: 'auto', label: t('Automatic') },
    ...BITRATES.map(({ kbps, profile }) => ({
      value: String(kbps),
      label: profile ? `${formatBitrate(kbps)} · ${t(profile)}` : formatBitrate(kbps),
    })),
  ];
  const chooseFps = (value: 30 | 60) => {
    setFps(value);
    try {
      localStorage.setItem(FPS_KEY, String(value));
    } catch {
      // Remembering the choice is a convenience; sharing works without it.
    }
  };

  let pending: AbortController | undefined;
  let request = 0;
  const cancel = () => {
    pending?.abort();
    pending = undefined;
    setStarting(false);
    request++;
  };
  const close = () => { cancel(); props.onClose(); };
  const selectTab = (next: Picked['kind']) => {
    if (next === tab()) return;
    setGame(false);
    setPicked(null);
    setTab(next);
  };
  const selection = () => {
    const choice = picked();
    if (!choice || choice.kind !== tab()) return null;
    const list = choice.kind === 'monitor' ? screenSources().monitors : screenSources().windows;
    return list.some(item => item.id === choice.id) ? choice : null;
  };
  const load = async () => {
    const latest = ++request;
    setGame(false);
    setLoading(true);
    await loadScreenSources();
    if (latest !== request) return;
    if (!selection()) setPicked(null);
    setLoading(false);
  };
  createEffect(on(() => props.open, (open) => {
    if (!open) return;
    let current = true;
    onCleanup(() => { current = false; cancel(); });
    setError(null);
    setPicked(null);
    setAudioScope('system');
    let savedAudio: string | null = null;
    try { savedAudio = localStorage.getItem(SHARE_AUDIO_KEY); } catch { /* storage unavailable */ }
    setAudioChoice(savedAudio === '1' || savedAudio === '0' ? savedAudio === '1' : undefined);
    setLoopbackSupported(undefined);
    void api.processLoopbackSupported().catch(() => false).then((supported) => {
      if (current) setLoopbackSupported(supported);
    });
    void load();
  }));

  const changeAudio = (enabled: boolean) => {
    setAudioChoice(enabled);
    try { localStorage.setItem(SHARE_AUDIO_KEY, enabled ? '1' : '0'); } catch { /* storage unavailable */ }
  };

  const start = async () => {
    const choice = selection();
    const audio = withAudio();
    if (!choice || loading() || audio === undefined || loopbackSupported() === undefined || starting()) return;
    const controller = new AbortController();
    pending = controller;
    setStarting(true);
    setError(null);
    const mode = choice.kind === 'window' && game() ? 'game' : choice.kind;
    const label = mode === 'game' ? `${t('Entire display')} · ${choice.label}` : choice.label;
    const failure = await startSharing(mode, choice.id, audio, label, audio && !excludesSelf() ? 'device' : choice.kind === 'window' && excludesSelf() ? audioScope() : 'system', fps(), bitrate(), controller, choice.pid);
    if (pending !== controller) return;
    pending = undefined;
    setStarting(false);
    if (controller.signal.aborted) return;
    if (failure) setError(failure);
    else props.onClose();
  };

  const monitors = () => screenSources().monitors;
  const windows = () => screenSources().windows;
  const empty = () => !loading() && (tab() === 'monitor' ? monitors().length === 0 : windows().length === 0);
  const isPicked = (kind: 'monitor' | 'window', id: number) => picked()?.kind === kind && picked()?.id === id;

  // The command has gone out with the choices as they were; changing them now would only mislead.
  const pickMonitor = (monitor: MonitorSource) => { if (starting()) return; setAudioScope('system'); setPicked({ kind: 'monitor', id: monitor.id, label: monitorName(monitor.name) }); };
  const pickWindow = (window: WindowSource) => { if (starting()) return; setGame(false); setAudioScope('system'); setPicked({ kind: 'window', id: window.id, label: window.title, pid: window.pid ?? undefined }); };

  return (
    <Modal open={props.open} onClose={close} title={t('Share your screen')} width="860px">
      <div class="col g16">
        <div class="tabs" role="tablist">
          <button type="button" role="tab" disabled={starting()} aria-selected={tab() === 'monitor'} class={`tab${tab() === 'monitor' ? ' on' : ''}`} onClick={() => selectTab('monitor')}>
            <Icon name="monitor" size="sm" />{t('Screens')}
          </button>
          <button type="button" role="tab" disabled={starting()} aria-selected={tab() === 'window'} class={`tab${tab() === 'window' ? ' on' : ''}`} onClick={() => selectTab('window')}>
            <Icon name="box" size="sm" />{t('Windows')}
          </button>
          <span class="grow" />
          <Button size="sm" variant="ghost" icon="refresh" disabled={starting()} onClick={() => void load()}>{t('Refresh')}</Button>
        </div>

        <Show when={error()}>
          <div class="auth-banner red" role="alert">
            <Icon name="warn" class="tr" />
            <div class="col grow"><strong class="fs13">{t('Could not start sharing')}</strong><span class="t2 fs12">{error()}</span></div>
          </div>
        </Show>

        <div class="picker-grid" role="listbox" aria-label={tab() === 'monitor' ? t('Screens') : t('Windows')}>
          <Show when={tab() === 'monitor'}>
            <For each={monitors()}>
              {(monitor, index) => (
                <div role="option" tabindex="0" aria-selected={isPicked('monitor', monitor.id)} class={`source${isPicked('monitor', monitor.id) ? ' sel' : ''}`}
                  onClick={() => pickMonitor(monitor)} onKeyDown={(event) => (event.key === 'Enter' || event.key === ' ') && (event.preventDefault(), pickMonitor(monitor))}>
                  <SourceThumb kind="monitor" id={monitor.id} index={index()} />
                  <div class="tmeta">
                    <Icon name="monitor" size="sm" class="t3" />
                    <div class="col grow"><strong class="fs13 trunc">{monitorName(monitor.name)}</strong><span class="t3 fs12">{monitor.width} × {monitor.height}</span></div>
                    <Show when={monitor.is_primary}><span class="tag admin">{t('Main')}</span></Show>
                  </div>
                </div>
              )}
            </For>
          </Show>
          <Show when={tab() === 'window'}>
            <For each={windows()}>
              {(window, index) => (
                <div role="option" tabindex="0" aria-selected={isPicked('window', window.id)} class={`source${isPicked('window', window.id) ? ' sel' : ''}`}
                  onClick={() => pickWindow(window)} onKeyDown={(event) => (event.key === 'Enter' || event.key === ' ') && (event.preventDefault(), pickWindow(window))}>
                  <SourceThumb kind="window" id={window.id} index={index()} minimized={window.is_minimized} />
                  <div class="tmeta">
                    <Icon name="box" size="sm" class="t3" />
                    <div class="col grow"><strong class="fs13 trunc" title={window.title}>{window.title}</strong><span class="t3 fs12 trunc">{window.app_name}</span></div>
                  </div>
                </div>
              )}
            </For>
          </Show>
          <Show when={empty()}>
            <div class="col center g8 picker-empty">
              <Icon name="monitor" size="xl" class="t3" />
              <strong>{tab() === 'monitor' ? t('No screens found') : t('No windows to share')}</strong>
              <span class="t2 fs13">{tab() === 'monitor' ? t('Check that a display is connected, then refresh.') : t('Open the window you want and refresh.')}</span>
            </div>
          </Show>
          <Show when={loading() && monitors().length + windows().length === 0}><span class="skel pulse picker-loading" /></Show>
        </div>

        <fieldset class="share-options" disabled={starting()} aria-busy={starting()}>
        <Show when={canShareGame && selection()?.kind === 'window'}>
          <div class="setrow">
            <div class="col grow">
              <strong class="fs13">{t('Fullscreen game')}</strong>
              <span class="t2 fs12">{t('Shares the entire display, including notifications, while the game is active. Alt+Tab pauses the picture. Shared audio stays on.')}</span>
            </div>
            <Toggle label={t('Fullscreen game')} checked={game()} onChange={setGame} />
          </div>
        </Show>
        <Show when={!game()}>
          <span class="t3 fs12">{tab() === 'monitor'
            ? t('For fullscreen games, share the display. Everything on it will be visible.')
            : canShareGame ? t('Only this window is visible. For a black or frozen game, enable Fullscreen game.') : t('Only this window is visible.')}</span>
        </Show>
        <Show when={tab() === 'window' && windows().some((window) => window.is_minimized)}>
          <span class="t3 fs12">{t('A minimized window shows up for viewers once you open it.')}</span>
        </Show>
        <div class="setrow">
          <strong class="fs13">{t('Frame rate')}</strong>
          <div class="tabs" role="group" aria-label={t('Frame rate')}>
            <button type="button" class={`tab${fps() === 30 ? ' on' : ''}`} aria-pressed={fps() === 30} onClick={() => chooseFps(30)}>30</button>
            <button type="button" class={`tab${fps() === 60 ? ' on' : ''}`} aria-pressed={fps() === 60} onClick={() => chooseFps(60)}>60</button>
          </div>
        </div>
        <div class="setrow">
          <strong class="fs13">{t('Target bitrate')}</strong>
          <span class="grow" />
          <div class="share-bitrate">
            <Select label={t('Target bitrate')} value={bitrate() ? String(bitrate()) : 'auto'} options={bitrateOptions()}
              onChange={(value) => setBitrate(BITRATES.find(({ kbps }) => String(kbps) === value)?.kbps)} />
          </div>
        </div>
        <Show when={fps() === 60}>
          <span class="t3 fs12">{t('Automatic supports up to 1080p and adapts to the connection. 2 and 4 Mbps send up to 720p, 6 Mbps and above up to 1080p.')}</span>
        </Show>
        <div class="setrow">
          <div class="col grow">
            <strong class="fs13">{t('Share system sound too')}</strong>
            <span class="t3 fs12">{withAudio() && picked()?.kind === 'window' && excludesSelf() && audioScope() === 'window' ? t('Audio from the application and its child processes. Other windows and tabs may be heard.') : excludesSelf() ? t('Everything your computer plays goes out with the picture, except voices from FinchSpeak.') : t('Everything your speakers play goes out with the picture.')}</span>
          </div>
          <Toggle label={t('Share system sound too')} checked={withAudio() ?? false} onChange={changeAudio} />
        </div>
        <Show when={withAudio() && picked()?.kind === 'window' && excludesSelf()}>
          <div class="setrow">
            <strong class="fs13">{t('Sound')}</strong>
            <div class="tabs" role="group" aria-label={t('Sound')}>
              <button type="button" class={`tab${audioScope() === 'system' ? ' on' : ''}`} aria-pressed={audioScope() === 'system'} onClick={() => setAudioScope('system')}>{t('Whole computer')}</button>
              <button type="button" class={`tab${audioScope() === 'window' ? ' on' : ''}`} aria-pressed={audioScope() === 'window'} onClick={() => setAudioScope('window')}>{t('Application audio')}</button>
            </div>
          </div>
        </Show>
        <Show when={withAudio() && !excludesSelf()}>
          <div class="auth-banner amber" role="note">
            <Icon name="warn" />
            <span class="fs13">{soundExclusionFailed()
              ? t('FinchSpeak could not be left out of the sound: with this switch on, people in the room will hear themselves with a delay.')
              : t("This version of Windows cannot leave FinchSpeak out of the sound: people in the room will hear themselves with a delay. Update to Windows 10 2004 or newer.")}</span>
          </div>
        </Show>
        <Show when={fps() !== 60}><span class="t3 fs12">{t('Pictures larger than 4K are scaled down before they are sent.')}</span></Show>
        </fieldset>

        <div class="row g8 dialog-actions-primary">
          <Button variant="secondary" onClick={close}>{t('Cancel')}</Button>
          <Button variant="primary" icon="share" loading={starting()} disabled={loading() || !selection() || withAudio() === undefined || loopbackSupported() === undefined} onClick={() => void start()}>{t('Start sharing')}</Button>
        </div>
      </div>
    </Modal>
  );
}
