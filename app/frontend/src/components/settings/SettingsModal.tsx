import { createEffect, createMemo, createSignal, For, onCleanup, onMount, Show } from 'solid-js';
import { api } from '../../services/api';
import { currentUser, logoutUser } from '../../stores/authStore';
import { channels } from '../../stores/chatStore';
import {
  deleteAvatar, endOtherSessions, endSession, loadSessions, profileMessage, profileOpen, saveDisplayName, savePassword, saveStatus, setProfileMessage, setProfileOpen, sessions, STATUS_TEXT_MAX,
} from '../../stores/profileStore';
import { presence, serverFeatures, statusTexts } from '../../stores/sessionStore';
import {
  isChannelMuted, muteChannel, prefs, unmuteChannel, updateAppearance, updateNotifications, updateOverlay, updatePrivacy,
} from '../../stores/settingsStore';
import { nestView, setNestView } from '../../stores/nestView';
import { availableUpdate, refreshUpdate } from '../../stores/updateStore';
import { UpdateAction } from '../UpdateAction';

import { overlayOpen, setOverlayPref, toggleOverlay } from '../../stores/overlayStore';
import type { UserStatus } from '../../types';
import { Avatar, Button, Field, Icon, type IconName, Modal, pushToast, Slider, Toggle } from '../../ui';
import { clock, dayLabel } from '../chat/chatFormat';
import { passwordStrength } from '../../ui/passwordStrength';
import { AvatarCropDialog, checkAvatarFile } from './AvatarCropDialog';
import { t } from '../../i18n';
import { VoiceSettingsPage } from '../voice/VoiceSettingsModal';
import { HotkeyButton } from '../voice/HotkeyButton';
import { ThemeEditor } from './ThemeEditor';
import { paletteFromImage, type ThemeColors } from '../../stores/themeColors';
import { encodeJoinSound } from '../../stores/joinSoundEncode';
import { invalidateJoinSound, previewJoinSound } from '../../stores/joinSound';
import { playTone } from '../../stores/tones';
import { previewRingtone, ringAvailable } from '../../stores/ringStore';
import { RINGTONE_IDS, RINGTONE_NAMES } from '../../stores/ringtones';
import { boardSounds, loadBoard, soundboardAvailable } from '../../stores/soundboardStore';
import { Select } from '../../ui/Select';

export const APP_VERSION = '0.1.0';

import { MemberActivity } from '../MemberActivity';

type Page = 'stats' | 'profile' | 'notifications' | 'appearance' | 'keys' | 'voice';
const PAGES: { id: Page; label: string; icon: IconName }[] = [
  { id: 'profile', label: 'Profile', icon: 'user' },
  { id: 'notifications', label: 'Notifications', icon: 'bell' },
  { id: 'appearance', label: 'Appearance', icon: 'sliders' },
  { id: 'voice', label: 'Voice and audio', icon: 'vol' },
  { id: 'stats', label: 'Server activity', icon: 'clock' },
  { id: 'keys', label: 'Keys and about', icon: 'key' },
];

const STATUSES: { id: UserStatus; label: string; dot: string }[] = [
  { id: 'online', label: 'Online', dot: 'on' },
  { id: 'idle', label: 'Idle', dot: 'idle' },
  { id: 'donotdisturb', label: 'Do not disturb', dot: 'dnd' },
];

function Row(props: { title: string; hint?: string; control: unknown }) {
  return (
    <div class="setrow">
      <div class="col grow"><strong class="fs13">{props.title}</strong><Show when={props.hint}><span class="t3 fs12">{props.hint}</span></Show></div>
      {props.control as never}
    </div>
  );
}

function ProfilePage() {
  const me = () => currentUser();
  const [name, setName] = createSignal(me()?.display_name ?? '');
  const [file, setFile] = createSignal<File | null>(null);
  const [fileError, setFileError] = createSignal<string | null>(null);
  const [current, setCurrent] = createSignal('');
  const [next, setNext] = createSignal('');
  const [again, setAgain] = createSignal('');
  const [text, setText] = createSignal(me()?.id ? statusTexts()[me()!.id] ?? '' : '');
  let picker: HTMLInputElement | undefined;
  onMount(() => void loadSessions());

  const myStatus = (): UserStatus => {
    const id = me()?.id;
    const s = id ? presence()[id] ?? me()?.status : undefined;
    return s && s !== 'offline' ? s : 'online';
  };
  const strength = () => passwordStrength(next());
  const mismatch = () => (again() && next() !== again() ? t('The passwords do not match') : undefined);

  const [offered, setOffered] = createSignal<ThemeColors | null>(null);
  const choose = (event: Event) => {
    const input = event.currentTarget as HTMLInputElement;
    const picked = input.files?.[0];
    input.value = '';
    if (!picked) return;
    const problem = checkAvatarFile(picked);
    setFileError(problem);
    if (!problem) setFile(picked);
  };

  return (
    <div class="col g24">
      <Show when={serverFeatures().includes('activity')}>
        <Row title={t("Show what I'm playing")}
          hint={t('FinchSpeak notices the game in front and shows its name to everyone on the server.')}
          control={<Toggle label={t("Show what I'm playing")} checked={prefs().privacy.shareActivity} onChange={(shareActivity) => updatePrivacy({ shareActivity })} />} />
      </Show>
      <div class="row g20">
        <Avatar name={me()?.display_name} id={me()?.id} src={me()?.avatar_url} size={96} status={myStatus() === 'idle' ? 'idle' : myStatus() === 'donotdisturb' ? 'dnd' : 'on'} />
        <div class="col g8">
          <div class="row g8">
            <input ref={picker} type="file" accept="image/png,image/jpeg,image/webp" hidden onChange={choose} />
          <Button variant="secondary" icon="image" onClick={() => picker?.click()}>{me()?.avatar_url ? t('Change picture') : t('Upload picture')}</Button>
          <Show when={me()?.avatar_url}><Button variant="ghost" icon="trash" onClick={() => void deleteAvatar()}>{t('Remove')}</Button></Show>
          </div>
          <span class="t3 fs12">{t('PNG, JPEG or WebP, up to 12 MB. You choose which part people see.')}</span>
          <Show when={fileError()}><span class="err"><Icon name="warn" size="sm" />{t(fileError()!)}</span></Show>
        </div>
      </div>
      <Show when={file()}>{(picked) => <AvatarCropDialog file={picked()} onClose={() => setFile(null)} onDone={(picture) => { setFile(null); setProfileMessage('Picture changed.'); paletteFromImage(picture).then(setOffered, () => undefined); }} />}</Show>

      <Show when={offered()}>
        {(palette) => (
          <div class="auth-banner info col g8" role="status" aria-label={t('Match the theme to your picture?')}>
            <strong class="fs13">{t('Match the theme to your picture?')}</strong>
            <div class="chips" aria-hidden="true" data-testid="theme-offer-swatches">
              <For each={['background', 'sidebar', 'surface', 'text', 'accent', 'signal'] as const}>{(key) => <i style={{ '--swatch-color': palette()[key] }} />}</For>
            </div>
            <div class="row g8">
              <Button size="sm" variant="primary" onClick={() => { updateAppearance({ theme: 'user', customColors: palette() }); setOffered(null); }}>{t('Apply theme')}</Button>
              <Button size="sm" variant="ghost" onClick={() => setOffered(null)}>{t('Not now')}</Button>
            </div>
          </div>
        )}
      </Show>

      <Show when={profileMessage()}><div class="auth-banner info" role="status"><Icon name="check" class="tc" /><span class="fs13">{t(profileMessage()!)}</span></div></Show>

      <form class="col g12" onSubmit={async (e) => { e.preventDefault(); await saveDisplayName(name()); }}>
        <Field label={t('Display name')} value={name()} onInput={setName} help={t('Shown to everyone. Up to 32 characters.')} />
        <div class="row g12 profile-meta">
          <span class="t3 fs12 grow">{t('Username')} <strong class="t2">@{me()?.username}</strong> · {t('cannot be changed')}</span>
          <Show when={me()?.role === 'admin'}><span class="tag admin">{t('Admin')}</span></Show>
          <Button type="submit" size="sm" variant="primary" disabled={!name().trim() || name().trim() === me()?.display_name}>{t('Save name')}</Button>
        </div>
      </form>

      <div class="col g12">
        <span class="field-label">{t('Status')}</span>
        <div class="seg" role="radiogroup" aria-label={t('Status')}>
          <For each={STATUSES}>
            {(option) => (
            <span role="radio" tabindex="0" aria-label={t(option.label)} aria-checked={myStatus() === option.id} class={myStatus() === option.id ? 'on' : ''}
                onClick={() => void saveStatus(option.id, text())} onKeyDown={(e) => (e.key === 'Enter' || e.key === ' ') && void saveStatus(option.id, text())}>
                <i class={`dot dot-gap ${option.dot}`} />{t(option.label)}
              </span>
            )}
          </For>
        </div>
        <form class="row g8" onSubmit={(e) => { e.preventDefault(); void saveStatus(myStatus(), text()); }}>
          <div class="grow"><Field label={t('Status text')} value={text()} onInput={(value) => setText(value.slice(0, STATUS_TEXT_MAX))} placeholder={t('In a meeting, back at 5')} /></div>
          <Button type="submit" size="sm" variant="secondary">{t('Set')}</Button>
        </form>
      </div>

      <form class="col g12" onSubmit={async (e) => { e.preventDefault(); if (await savePassword(current(), next(), again())) { setCurrent(''); setNext(''); setAgain(''); } }}>
        <span class="field-label">{t('Change password')}</span>
        <Field label={t('Current password')} type="password" value={current()} onInput={setCurrent} autocomplete="current-password" />
        <Field label={t('New password')} type="password" value={next()} onInput={setNext} autocomplete="new-password" />
        <Show when={next()}>
          <div class="row g8">{[1, 2, 3, 4].map((step) => <div class={`strength-seg${strength().score >= step ? ' on' : ''}`} />)}<span class="fs12 ty b fit">{t(strength().label)}</span></div>
        </Show>
        <Field label={t('Repeat the new password')} type="password" value={again()} onInput={setAgain} autocomplete="new-password" error={mismatch()} />
        <span class="t3 fs12">{t('Changing the password signs you out on your other devices.')}</span>
        <div class="row" style={{ 'justify-content': 'flex-end' }}><Button type="submit" variant="secondary" disabled={!current() || !next() || next() !== again()}>{t('Change password')}</Button></div>
      </form>

      <div class="col g12">
        <span class="field-label">{t('Devices')}</span>
        <For each={sessions()}>
          {(device) => (
            <div class="setrow">
              <div class="col grow">
                <strong class="fs13">{device.device_name ?? t('Unknown device')}<Show when={device.current}> · {t('This computer')}</Show></strong>
                <span class="t3 fs12">{t('Last active {when}', { when: `${dayLabel(device.last_seen_at)}, ${clock(device.last_seen_at)}` })}</span>
              </div>
              <Button size="sm" variant="secondary" onClick={() => void endSession(device.id)}>{t('End')}</Button>
            </div>
          )}
        </For>
        <Show when={sessions().some((device) => !device.current)}>
          <div class="row" style={{ 'justify-content': 'flex-end' }}><Button variant="secondary" onClick={() => void endOtherSessions()}>{t('Sign out everywhere else')}</Button></div>
        </Show>
      </div>

      <div class="row g12 between">
        <span class="t3 fs12">{t('Signed in as')} <strong class="t2">{me()?.username}</strong></span>
        <Button variant="danger-ghost" icon="logout" onClick={() => { setProfileOpen(false); void logoutUser(); }}>{t('Log out')}</Button>
      </div>
    </div>
  );
}

function JoinSoundRow() {
  const [has, setHas] = createSignal(false);
  const [busy, setBusy] = createSignal(false);
  const [error, setError] = createSignal<string | null>(null);
  let picker: HTMLInputElement | undefined;
  const myId = () => currentUser()?.id;
  onMount(() => {
    const id = myId();
    if (id) void api.downloadJoinSound(id).then((bytes) => setHas(bytes !== null), () => undefined);
  });
  const choose = async (event: Event) => {
    const input = event.currentTarget as HTMLInputElement;
    const picked = input.files?.[0];
    input.value = '';
    if (!picked) return;
    setBusy(true);
    setError(null);
    try {
      await api.uploadJoinSound(await encodeJoinSound(picked));
      if (myId()) invalidateJoinSound(myId()!);
      setHas(true);
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      setBusy(false);
    }
  };
  const reset = async () => {
    setError(null);
    try {
      await api.removeJoinSound();
      if (myId()) invalidateJoinSound(myId()!);
      setHas(false);
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    }
  };
  return (
    <div class="setrow">
      <div class="col grow">
        <strong class="fs13">{t('Join sound')}</strong>
        <span class="t3 fs12">{t('Everyone in the room hears it when you join. Up to 2 seconds.')}</span>
        <Show when={error()}><span class="err"><Icon name="warn" size="sm" />{error()}</span></Show>
      </div>
      <div class="row g8">
        <input ref={picker} type="file" accept="audio/*" hidden onChange={(event) => void choose(event)} />
        <Button size="sm" variant="secondary" disabled={busy()} onClick={() => picker?.click()}>{t('Choose file')}</Button>
        <Show when={has()}>
          <Button size="sm" variant="secondary" onClick={() => { const id = myId(); if (id) void previewJoinSound(id); }}>{t('Play')}</Button>
          <Button size="sm" variant="ghost" onClick={() => void reset()}>{t('Reset to default')}</Button>
        </Show>
      </div>
    </div>
  );
}

/** The melody people hear when I ring them: birdsong made in code, or any sound of the server's soundboard. */
function RingtoneRow() {
  onMount(() => { if (soundboardAvailable()) void loadBoard(); });
  const chosen = () => prefs().notifications.ringtone;
  const options = () => {
    const list = [
      ...RINGTONE_IDS.map((id) => ({ value: id as string, label: t(RINGTONE_NAMES[id]) })),
      ...boardSounds().map((sound) => ({ value: `sound:${sound.id}`, label: `${sound.emoji?.trim() || '♪'} ${sound.name}` })),
    ];
    // Its sound may be deleted or belong to another server; the choice still shows as what it is.
    return list.some((option) => option.value === chosen()) ? list : [...list, { value: chosen(), label: t('A soundboard sound') }];
  };
  return (
    <div class="setrow">
      <div class="col grow"><strong class="fs13">{t('Ringtone of my calls')}</strong><span class="t3 fs12">{t('The person you ring hears it. Sounds from the soundboard work too.')}</span></div>
      <div class="row g8">
        <div class="field-narrow"><Select label={t('Ringtone of my calls')} value={chosen()} options={options()} onChange={(v) => updateNotifications({ ringtone: v })} /></div>
        <Button size="sm" variant="secondary" icon="play" onClick={() => previewRingtone(chosen())}>{t('Listen')}</Button>
      </div>
    </div>
  );
}

function NotificationsPage() {
  const n = () => prefs().notifications;
  const textChannels = () => channels().filter((channel) => channel.channel_type === 'text');
  return (
    <div class="col g8">
      <Row title={t('Mentions')} hint={t('A notification when someone mentions you, even if the window is in the background.')} control={<Toggle label={t('Mentions')} checked={n().mentions} onChange={(v) => updateNotifications({ mentions: v })} />} />
      <Row title={t('Every message')} hint={t('Also for channels you are not looking at.')} control={<Toggle label={t('Every message')} checked={n().allMessages} onChange={(v) => updateNotifications({ allMessages: v })} />} />
      <Row title={t('Someone joins my voice room')} control={<Toggle label={t('Someone joins my voice room')} checked={n().voiceJoin} onChange={(v) => updateNotifications({ voiceJoin: v })} />} />
      <Row title={t('Replies to my messages')} control={<Toggle label={t('Replies to my messages')} checked={n().replies} onChange={(v) => updateNotifications({ replies: v })} />} />
      <Row title={t('Calls to fly to a room')} control={<Toggle label={t('Calls to fly to a room')} checked={n().flockCalls} onChange={(v) => updateNotifications({ flockCalls: v })} />} />
      <Row title={t('Someone starts sharing a screen in my room')} control={<Toggle label={t('Someone starts sharing a screen in my room')} checked={n().screenShares} onChange={(v) => updateNotifications({ screenShares: v })} />} />
      <Row title={t('Sounds')} hint={t('A short tone for mentions and for people joining.')} control={<Toggle label={t('Sounds')} checked={n().sounds} onChange={(v) => updateNotifications({ sounds: v })} />} />
      <div class="setrow">
        <div class="col grow"><strong class="fs13">{t('Sound set')}</strong><span class="t3 fs12">{t('Birds are short synthesised chirps; soft are the gentler first tones.')}</span></div>
        <div class="row g8">
          <div class="field-narrow"><Select label={t('Sound set')} value={n().soundSet} options={[{ value: 'birds', label: t('Birds') }, { value: 'soft', label: t('Soft') }]} onChange={(v) => updateNotifications({ soundSet: v })} /></div>
          <Button size="sm" variant="secondary" icon="play" onClick={() => playTone('mention')}>{t('Listen')}</Button>
        </div>
      </div>
      <div class="setrow">
        <div class="col grow"><strong class="fs13">{t('Sound volume')}</strong></div>
        <div class="field-slider"><Slider label={t('Sound volume')} min={0} max={1} step={0.05} value={n().soundVolume} onChange={(v) => updateNotifications({ soundVolume: v })} /></div>
      </div>
      <JoinSoundRow />
      <Show when={ringAvailable()}>
        <RingtoneRow />
        <Row title={t('Call sounds')} hint={t('The melody when someone rings you and the tone while you ring someone.')} control={<Toggle label={t('Call sounds')} checked={n().ringSounds} onChange={(v) => updateNotifications({ ringSounds: v })} />} />
      </Show>
      <Row title={t('Sounds for voice actions')} hint={t('Joining and leaving, microphone and sound on or off, push-to-talk.')} control={<Toggle label={t('Sounds for voice actions')} checked={n().voiceSounds} onChange={(v) => updateNotifications({ voiceSounds: v })} />} />
      <Row title={t('Flash the taskbar')} hint={t('While the window is in the background.')} control={<Toggle label={t('Flash the taskbar')} checked={n().flash} onChange={(v) => updateNotifications({ flash: v })} />} />
      <span class="field-label gap-top-16">{t('Muted channels')}</span>
      <For each={textChannels()}>
        {(channel) => (
          <div class="setrow">
            <div class="col grow"><strong class="fs13">#{channel.name}</strong><Show when={isChannelMuted(channel.id)}><span class="t3 fs12">{t('Muted')}</span></Show></div>
            <Show when={isChannelMuted(channel.id)} fallback={
              <div class="row g8">
                <Button size="sm" variant="secondary" onClick={() => muteChannel(channel.id, 60 * 60 * 1000)}>{t('1 hour')}</Button>
                <Button size="sm" variant="secondary" onClick={() => muteChannel(channel.id, 8 * 60 * 60 * 1000)}>{t('8 hours')}</Button>
                <Button size="sm" variant="secondary" onClick={() => muteChannel(channel.id, null)}>{t('Until I turn it on')}</Button>
              </div>
            }>
              <Button size="sm" variant="primary" onClick={() => unmuteChannel(channel.id)}>{t('Turn on')}</Button>
            </Show>
          </div>
        )}
      </For>
    </div>
  );
}

function SpeakingPreview() {
  const me = currentUser;
  const query = window.matchMedia?.('(prefers-reduced-motion: reduce)');
  const [systemReduced, setSystemReduced] = createSignal(query?.matches ?? false);
  const onChange = (event: MediaQueryListEvent) => setSystemReduced(event.matches);
  query?.addEventListener?.('change', onChange);
  onCleanup(() => query?.removeEventListener?.('change', onChange));

  let avatar!: HTMLSpanElement;
  const playing = createMemo(() => profileOpen() && !prefs().appearance.reduceMotion && !systemReduced());
  createEffect(() => {
    if (!playing()) return;
    let phase = 0;
    const tick = () => {
      avatar.style.setProperty('--lvl', String(0.6 + 0.4 * Math.sin(phase)));
      phase += 0.32;
    };
    tick();
    const timer = setInterval(tick, 80);
    onCleanup(() => {
      clearInterval(timer);
      avatar.style.removeProperty('--lvl');
    });
  });

  return <Avatar ref={(el) => { avatar = el; }} name={me()?.display_name || me()?.username} id={me()?.id} src={me()?.avatar_url} size={56} speaking />;
}

function AppearancePage() {
  const a = () => prefs().appearance;
  const [autostart, setAutostart] = createSignal(false);
  onMount(async () => {
    try { setAutostart(await api.autostartEnabled()); } catch { /* shown as off */ }
  });
  const changeAutostart = async (on: boolean) => {
    try {
      await api.setAutostart(on);
      setAutostart(on);
    } catch (err) {
      pushToast({ kind: 'error', title: t('Could not change the startup setting'), text: String(err).replace(/^Error:\s*/, '') });
    }
  };
  const seg = <T extends string>(label: string, value: T, options: [T, string][], set: (v: T) => void) => (
    <div class="seg" role="radiogroup" aria-label={label}>
      <For each={options}>{([id, text]) => <span role="radio" tabindex="0" aria-checked={value === id} class={value === id ? 'on' : ''} onClick={() => set(id)} onKeyDown={(e) => (e.key === 'Enter' || e.key === ' ') && set(id)}>{text}</span>}</For>
    </div>
  );
  return (
    <div class="col g8">
      <Row title={t('Interface')} hint={t('Finch turns the whole window into a tree: voice rooms are nests, text channels are birdhouses.')} control={seg(t('Interface'), nestView() ? 'finch' : 'classic', [['classic', t('Classic')], ['finch', t('Finch')]], (mode) => setNestView(mode === 'finch'))} />
      <Row title={t('Theme')} control={seg(t('Theme'), a().theme, [['claude', 'Claude Dark'], ['bullfinch', t('Bullfinch')], ['custom', 'Finch Custom'], ['user', t('My colors')], ['winter', t('Winter')]], (theme) => updateAppearance({ theme }))} />
      <Show when={a().theme === 'winter'}>
        <Row title={t('Snowfall')} control={<Toggle label={t('Snowfall')} checked={a().snow} onChange={(snow) => updateAppearance({ snow })} />} />
      </Show>
      <Show when={a().theme === 'user'}><ThemeEditor /></Show>
      <Row title={t('Language')} control={seg(t('Language'), a().language, [['ru', 'Русский'], ['en', 'English']], (language) => updateAppearance({ language }))} />
      <Row title={t('Density')} hint={t('Compact fits more messages on the screen.')} control={seg(t('Density'), a().density, [['comfortable', t('Comfortable')], ['compact', t('Compact')]], (density) => updateAppearance({ density }))} />
      <Row title={t('Text size')} control={seg(t('Text size'), a().textSize, [['small', t('Small')], ['medium', t('Medium')], ['large', t('Large')]], (textSize) => updateAppearance({ textSize }))} />
      <Row
        title={t('Speaking animation')}
        hint={t("How your avatar and others' react to voice.")}
        control={
          <div class="row g12 speaking-animation-control">
            {seg(t('Speaking animation'), a().speakingStyle, [['pulse', t('Pulse')], ['ring', t('Ring')], ['waves', t('Waves')], ['bars', t('Equalizer')], ['glow', t('Glow')]], (speakingStyle) => updateAppearance({ speakingStyle }))}
            <SpeakingPreview />
          </div>
        }
      />
      <Row title={t('Reduce motion')} hint={t('Turns off pulsing rings and slides.')} control={<Toggle label={t('Reduce motion')} checked={a().reduceMotion} onChange={(v) => updateAppearance({ reduceMotion: v })} />} />
      <Row title={t('Start with Windows')} hint={t('Starts hidden in the tray and signs you in.')} control={<Toggle label={t('Start with Windows')} checked={autostart()} onChange={(v) => void changeAutostart(v)} />} />
      <Row title={t('Members panel')} hint={t('The list of people on the right.')} control={<Toggle label={t('Members panel')} checked={a().showMembers} onChange={(v) => updateAppearance({ showMembers: v })} />} />
      <MiniWindowRows />
    </div>
  );
}

/** The mini window block of the Appearance page: open it, show it during games, click-through, opacity. */
function MiniWindowRows() {
  const o = () => prefs().overlay;
  return (
    <>
      <Row title={t('Mini window')} hint={t('Turn off to hide the mini window everywhere.')} control={<Toggle label={t('Mini window')} checked={o().enabled} onChange={(v) => setOverlayPref({ enabled: v })} />} />
      <Show when={o().enabled}>
        <Row title={t('Mini window')} hint={t('Shows the people of your room over other windows.')} control={<Toggle label={t('Mini window')} checked={overlayOpen()} onChange={() => void toggleOverlay()} />} />
      </Show>
      <Row title={t('Show during games')} hint={t('Windows does not show the mini window over exclusive full-screen games: set the game to windowed borderless mode.')} control={<Toggle label={t('Show during games')} checked={o().autoInGame} onChange={(v) => setOverlayPref({ autoInGame: v })} />} />
      <Row title={t('Click-through')} hint={t('Mouse clicks go through the mini window to the window below it.')} control={<Toggle label={t('Click-through')} checked={o().clickThrough} onChange={(v) => setOverlayPref({ clickThrough: v })} />} />
      <Row title={t('Opacity')} control={<div class="field-slider"><Slider label={t('Opacity')} min={0.3} max={1} step={0.05} value={o().opacity} onChange={(v) => updateOverlay({ opacity: v })} /></div>} />
    </>
  );
}

function KeysPage() {
  const [info, setInfo] = createSignal<{ server_url: string | null; hostname: string | null; fingerprint: string | null }>({ server_url: null, hostname: null, fingerprint: null });
  const [version, setVersion] = createSignal(APP_VERSION);
  const update = availableUpdate;
  const [checking, setChecking] = createSignal(false);
  const [upToDate, setUpToDate] = createSignal(false);
  onMount(async () => {
    try { setInfo(await api.serverInfo()); } catch { /* shown as unknown */ }
    try { setVersion(await api.appVersion()); } catch { /* keep the built-in text */ }
  });
  const checkForUpdate = async () => {
    setChecking(true);
    setUpToDate(false);
    try {
      const found = await refreshUpdate();
      setUpToDate(!found);
    } catch (err) {
      pushToast({ kind: 'error', title: t('Could not check for updates'), text: String(err).replace(/^Error:\s*/, '') });
    } finally {
      setChecking(false);
    }
  };


  const diagnostics = createMemo(() => [
    `FinchSpeak ${version()}`,
    `Server: ${info().server_url ?? 'unknown'}`,
    `Certificate: ${info().fingerprint ?? 'unknown'}`,
    `Agent: ${navigator.userAgent}`,
  ].join('\n'));
  const copy = (text: string, what: 'Fingerprint' | 'Diagnostics') => { void navigator.clipboard?.writeText(text); pushToast({ kind: 'success', title: t(what === 'Fingerprint' ? 'Fingerprint copied' : 'Diagnostics copied') }); };

  return (
    <div class="col g16">
      <span class="field-label">{t('Keys')}</span>
      <div class="setrow">
        <div class="col grow"><strong class="fs13">{t('Push to talk')}</strong><span class="t3 fs12">{t('Held to speak; works in the background.')}</span></div>
        <HotkeyButton action="push_to_talk" />
      </div>
      <div class="setrow">
        <div class="col grow"><strong class="fs13">{t('Mute microphone')}</strong><span class="t3 fs12">{t('Pressed to mute or unmute; works in the background.')}</span></div>
        <HotkeyButton action="toggle_mute" />
      </div>
      <div class="setrow">
        <div class="col grow"><strong class="fs13">{t('Turn sound off')}</strong><span class="t3 fs12">{t('Pressed to turn all sound off or on; works in the background.')}</span></div>
        <HotkeyButton action="toggle_deafen" />
      </div>
      <div class="setrow">
        <div class="col grow"><strong class="fs13">{t('Mini window')}</strong><span class="t3 fs12">{t('Pressed to show or hide the mini window.')}</span></div>
        <HotkeyButton action="overlay" />
      </div>
      <div class="col g8">
        <For each={[['Enter', 'Send the message'], ['Shift + Enter', 'New line'], ['Esc', 'Cancel an edit, a reply or a dialog'], ['@', 'Mention someone']]}>
          {([key, what]) => <div class="row g12"><span class="kbd">{key}</span><span class="t2 fs13">{t(what)}</span></div>}
        </For>
      </div>

      <span class="field-label gap-top-8">{t('About')}</span>
      <div class="col g8">
        <div class="row g12 between"><span class="t2">{t('Version')}</span><strong>{version()}</strong></div>
        <div class="row g12 between">
          <span class="t2">{t('Updates')}</span>
          <Show when={update()} fallback={<Button size="sm" variant="secondary" icon="refresh" loading={checking()} onClick={() => void checkForUpdate()}>{upToDate() ? t('You have the newest version') : t('Check for updates')}</Button>}>
            <UpdateAction />
          </Show>
        </div>
        <Show when={update()}>{found => <span class="t3 fs12">FinchSpeak {found().version}</span>}</Show>
        <Show when={update()?.notes}><span class="t3 fs12">{update()!.notes}</span></Show>
        <div class="row g12 between"><span class="t2">{t('Server')}</span><strong class="trunc">{info().server_url ?? t('unknown')}</strong></div>
        <div class="col g4">
          <span class="t2">{t('Certificate fingerprint (SHA-256)')}</span>
          <div class="fp-grid plain fp-value">{info().fingerprint ?? t('unknown')}</div>
          <Show when={info().fingerprint}><Button size="sm" variant="ghost" icon="copy" onClick={() => copy(info().fingerprint!, 'Fingerprint')}>{t('Copy fingerprint')}</Button></Show>
        </div>
        <Button variant="secondary" icon="copy" onClick={() => copy(diagnostics(), 'Diagnostics')}>{t('Copy diagnostics')}</Button>
      </div>
    </div>
  );
}

/** F1-F4 in one window: profile, notifications, appearance, keys and about. */
export function SettingsModal() {
  const [page, setPage] = createSignal<Page>('profile');
  const hasStats = () => serverFeatures().includes('member_activity');
  createEffect(() => { if (!hasStats() && page() === 'stats') setPage('profile'); });
  return (
    <Modal open={profileOpen()} onClose={() => { setProfileOpen(false); setProfileMessage(null); }} title={t('Settings')} width="860px">
      <div class="settings">
        <nav class="setnav" aria-label={t('Settings sections')}>
          <For each={PAGES.filter(item => item.id !== 'stats' || hasStats())}>
            {(item) => (
              <button type="button" class={`si${page() === item.id ? ' on' : ''}`} aria-current={page() === item.id ? 'page' : undefined} onClick={() => setPage(item.id)}>
                <Icon name={item.icon} size="sm" />{t(item.label)}
              </button>
            )}
          </For>
        </nav>
        <div class="settings-page">
          <Show when={page() === 'profile'}><ProfilePage /></Show>
          <Show when={page() === 'notifications'}><NotificationsPage /></Show>
          <Show when={page() === 'appearance'}><AppearancePage /></Show>
          <Show when={page() === 'voice'}><VoiceSettingsPage /></Show>
          <Show when={page() === 'stats' && hasStats()}>
            <div class="col g16">
              <h2>{t('Server activity')}</h2>
              <Show when={serverFeatures().includes('game_stats') && serverFeatures().includes('activity')}>
                <Row title={t('Save my playtime')} hint={t('All servers you connect to can show your shared games and playtime to members. Turning this off stops new entries. Past totals remain.')}
                  control={<Toggle label={t('Save my playtime')} checked={prefs().privacy.trackGames}
                    onChange={(trackGames) => updatePrivacy({ trackGames })} />} />
                <Show when={prefs().privacy.trackGames && !prefs().privacy.shareActivity}>
                  <p class="fs12 t3">{t('Enable game sharing in Profile to start recording.')}</p>
                </Show>
              </Show>
              <MemberActivity onClose={() => setProfileOpen(false)} />
            </div>
          </Show>
          <Show when={page() === 'keys'}><KeysPage /></Show>
        </div>
      </div>
    </Modal>
  );
}
