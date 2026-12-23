import { createSignal } from 'solid-js';
import { render } from 'solid-js/web';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';

const core = vi.hoisted(() => ({ invoke: vi.fn(async () => undefined) }));
vi.mock('@tauri-apps/api/core', () => ({ invoke: core.invoke, Channel: class { onmessage: unknown = null; } }));

import { api } from '../../services/api';
import { setCurrentUser } from '../../stores/authStore';
import { setScreenAudioSource, endedShare, setEndedShare, setIsSharing, setScreenSources, setSharingInfo, setShareStats, setWatching } from '../../stores/screenState';
import { formatBitrate } from '../../i18n';
import { resetSessionState, setConnectionStatus, setKnownUsers } from '../../stores/sessionStore';
import { setPingRtt, setVoiceParticipants } from '../../stores/voiceStore';
import { screenHandlers, watchShare } from '../../stores/screenStore';
import { setVolumes } from '../../stores/volumeStore';
import { DEFAULT_PREFS, setPrefs } from '../../stores/settingsStore';
import { clearToasts } from '../../ui';
import { monitorName, SharePickerModal } from './SharePickerModal';
import { SharerPill } from './SharerPill';
import { EndedPanel, ViewerPanel } from './ViewerPanel';

let dispose: (() => void) | undefined;
const mount = (view: () => unknown) => {
  const host = document.createElement('div');
  document.body.appendChild(host);
  dispose = render(view as () => never, host);
  return host;
};
const flush = () => new Promise((resolve) => setTimeout(resolve, 0));
const button = (text: string) => Array.from(document.querySelectorAll('button')).find((b) => b.textContent?.includes(text)) as HTMLButtonElement;
const shareAudioToggle = () => document.querySelector<HTMLButtonElement>('[aria-label="Share system sound too"]')!;

const sources = {
  monitors: [
    { id: 1, name: 'DISPLAY1', width: 2560, height: 1440, is_primary: true },
    { id: 2, name: 'DISPLAY2', width: 1920, height: 1080, is_primary: false },
  ],
  windows: [{ id: 9, title: 'Rocket League', app_name: 'RocketLeague.exe', width: 1920, height: 1080 }],
};

beforeEach(() => {
  setPrefs({ ...DEFAULT_PREFS, appearance: { ...DEFAULT_PREFS.appearance, language: 'en' } });
  vi.restoreAllMocks();
  core.invoke.mockClear();
  localStorage.clear();
  resetSessionState();
  clearToasts();
  setVolumes({});
  setCurrentUser({ id: 'me', username: 'alice', display_name: 'Alice', role: 'member' });
  setKnownUsers([]);
  setConnectionStatus('connected');
  setScreenSources({ monitors: [], windows: [] });
  setWatching(null);
  setEndedShare(null);
  setIsSharing(false);
  setSharingInfo(null);
  setShareStats(null);
  setVoiceParticipants([{ user_id: 'carol', peer_id: 5, username: 'Carol', channel_id: 'room' }]);
  vi.spyOn(api, 'listScreenSources').mockResolvedValue(sources);
  vi.spyOn(api, 'captureThumbnail').mockResolvedValue(new Uint8Array([0xff, 0xd8, 0xff]).buffer as ArrayBuffer);
  vi.stubGlobal('URL', { createObjectURL: () => 'blob:preview', revokeObjectURL: vi.fn() });
});
afterEach(() => {
  dispose?.();
  dispose = undefined;
  document.body.innerHTML = '';
  vi.unstubAllGlobals();
  vi.useRealTimers();
});

// ---- picker (E1/E2)

it('requires explicit display consent per game window and resets it on a tab change', async () => {
  vi.spyOn(navigator, 'userAgent', 'get').mockReturnValue('Windows NT 10.0');
  const start = vi.spyOn(api, 'startScreenShare').mockResolvedValue(1);
  mount(() => <SharePickerModal open onClose={() => {}} />);
  await flush();
  const pick = () => {
    button('Windows').click();
    document.querySelector<HTMLElement>('[role="option"]')!.click();
  };
  pick();
  const game = () => document.querySelector<HTMLButtonElement>('[aria-label="Fullscreen game"]')!;
  expect(game().getAttribute('aria-checked')).toBe('false');
  game().click();
  expect(document.body.textContent).toContain('including notifications');
  expect(document.body.textContent).toContain('Shared audio stays on');
  button('Screens').click();
  pick();
  expect(game().getAttribute('aria-checked')).toBe('false');
  game().click();
  button('Start sharing').click();
  await flush();
  expect(start.mock.calls[0].slice(0, 2)).toEqual(['game', 9]);
});

it('FS-040 requires a choice on the visible tab, even when returning to Screens', async () => {
  const start = vi.spyOn(api, 'startScreenShare').mockResolvedValue(1);
  mount(() => <SharePickerModal open onClose={() => {}} />);
  await flush();
  document.querySelector<HTMLElement>('[role="option"]')!.click();
  button('Windows').click();
  button('Start sharing').click();
  expect(start).not.toHaveBeenCalled();
  button('Screens').click();
  expect(button('Start sharing').disabled).toBe(true);
});

it.each(['empty', 'error'])('FS-042 invalidates the window on %s refresh', async (result) => {
  const start = vi.spyOn(api, 'startScreenShare').mockResolvedValue(1);
  mount(() => <SharePickerModal open onClose={() => {}} />);
  await flush();
  button('Windows').click();
  document.querySelector<HTMLElement>('[role="option"]')!.click();
  expect(button('Start sharing').disabled).toBe(false);
  if (result === 'empty') vi.mocked(api.listScreenSources).mockResolvedValueOnce({ ...sources, windows: [] });
  else vi.mocked(api.listScreenSources).mockRejectedValueOnce('failed');
  button('Refresh').click();
  await flush();
  button('Start sharing').click();
  expect(start).not.toHaveBeenCalled();
  expect(button('Start sharing').disabled).toBe(true);
});

it('FS-041 Cancel discards the delayed reply and closes only once', async () => {
  const cancel = vi.spyOn(api, 'cancelScreenShare').mockResolvedValue();
  let resolve!: (generation: number) => void;
  const start = vi.spyOn(api, 'startScreenShare').mockImplementation(() => new Promise<number>(done => { resolve = done; }));
  const close = vi.fn();
  mount(() => <><SharePickerModal open onClose={close} /><SharerPill /></>);
  await flush();
  document.querySelector<HTMLElement>('[role="option"]')!.click();
  button('Start sharing').click();
  expect(start).toHaveBeenCalledOnce();
  button('Cancel').click();
  expect(cancel).toHaveBeenCalledExactlyOnceWith(start.mock.calls[0][6]);
  resolve(27);
  await flush();
  expect(document.querySelector('.sharer-pill')).toBeNull();
  expect(close).toHaveBeenCalledOnce();
});

it('FS-043 the pill switches to video only on audio failure', async () => {
  vi.spyOn(api, 'processLoopbackSupported').mockResolvedValue(true);
  vi.spyOn(api, 'startScreenShare').mockResolvedValue(27);
  mount(() => <><SharePickerModal open onClose={() => {}} /><SharerPill /></>);
  await flush();
  document.querySelector<HTMLElement>('[role="option"]')!.click();
  button('Start sharing').click();
  await flush();
  screenHandlers['screen-audio-failed']({ generation: 27, reason: 'failed' });
  expect(document.querySelector('.sharer-pill')?.textContent).toContain('Without sound');
});

it('lists screens with name, size and a Main badge, requires explicit selection, and shows live previews', async () => {
  mount(() => <SharePickerModal open onClose={() => {}} />);
  await flush();
  await flush();
  const tiles = Array.from(document.querySelectorAll('[role="option"]'));
  expect(tiles.map((tile) => tile.querySelector('strong')?.textContent)).toEqual(['DISPLAY1', 'DISPLAY2']);
  expect(tiles[0].textContent).toContain('2560 × 1440');
  expect(tiles[0].textContent).toContain('Main');
  expect(tiles[0].getAttribute('aria-selected')).toBe('false');
  expect(tiles[1].getAttribute('aria-selected')).toBe('false');
  await new Promise((resolve) => setTimeout(resolve, 400));
  expect(api.captureThumbnail).toHaveBeenCalledWith('monitor', 1, 320);
  expect(document.querySelector('.source img')).not.toBeNull();
});

it('the Windows tab lists windows with their app, and starting shares exactly the chosen source', async () => {
  const start = vi.spyOn(api, 'startScreenShare').mockResolvedValue();
  const closed = vi.fn();
  mount(() => <SharePickerModal open onClose={closed} />);
  await flush();
  button('Windows').click();
  await flush();
  const tile = document.querySelector('[role="option"]') as HTMLElement;
  expect(tile.textContent).toContain('Rocket League');
  expect(tile.textContent).toContain('RocketLeague.exe');
  tile.click();
  await flush();
  button('Start sharing').click();
  await flush();
  await flush();
  expect(start).toHaveBeenCalledWith('window', 9, false, 'system', 30, undefined, expect.any(Number), null, undefined);
  expect(closed).toHaveBeenCalled();
});

it('unsupported Windows warns that viewers hear themselves, and sound is passed on', async () => {
  vi.spyOn(api, 'processLoopbackSupported').mockResolvedValue(false);
  const start = vi.spyOn(api, 'startScreenShare').mockResolvedValue();
  mount(() => <SharePickerModal open onClose={() => {}} />);
  await flush();
  expect(shareAudioToggle().getAttribute('aria-checked')).toBe('false');
  expect(document.body.textContent).not.toContain('hear themselves');
  shareAudioToggle().click();
  await flush();
  expect(localStorage.getItem('finchspeak.shareAudio')).toBe('1');
  expect(document.body.textContent).toContain('This version of Windows cannot leave FinchSpeak out of the sound: people in the room will hear themselves with a delay. Update to Windows 10 2004 or newer.');
  document.querySelector<HTMLElement>('[role="option"]')!.click();
  button('Start sharing').click();
  await flush();
  await flush();
  expect(start).toHaveBeenCalledWith('monitor', 1, true, 'device', 30, undefined, expect.any(Number), null, undefined);
});

it('a capture that fails stays in the dialog with the reason, and Cancel does not share anything', async () => {
  const start = vi.spyOn(api, 'startScreenShare').mockRejectedValue('Windows refused to capture this screen');
  const closed = vi.fn();
  mount(() => <SharePickerModal open onClose={closed} />);
  await flush();
  document.querySelector<HTMLElement>('[role="option"]')!.click();
  button('Start sharing').click();
  await flush();
  await flush();
  expect(document.querySelector('[role="alert"]')?.textContent).toContain('Windows refused to capture this screen');
  expect(closed).not.toHaveBeenCalled();
  start.mockClear();
  button('Cancel').click();
  expect(closed).toHaveBeenCalled();
  expect(start).not.toHaveBeenCalled();
});

it('says so when there is nothing to share', async () => {
  (api.listScreenSources as ReturnType<typeof vi.fn>).mockResolvedValue({ monitors: [], windows: [] });
  mount(() => <SharePickerModal open onClose={() => {}} />);
  await flush();
  await flush();
  expect(document.body.textContent).toContain('No screens found');
  expect(button('Start sharing').disabled).toBe(true);
});

it('a minimized window is listed with a Minimized placeholder instead of a picture, and can be shared', async () => {
  (api.listScreenSources as ReturnType<typeof vi.fn>).mockResolvedValue({
    monitors: [],
    windows: [{ id: 12, title: 'Rocket League', app_name: 'RocketLeague.exe', width: 0, height: 0, is_minimized: true }],
  });
  const start = vi.spyOn(api, 'startScreenShare').mockResolvedValue();
  mount(() => <SharePickerModal open onClose={() => {}} />);
  await flush();
  button('Windows').click();
  await flush();
  const tile = document.querySelector('[role="option"]') as HTMLElement;
  expect(tile.textContent).toContain('Rocket League');
  expect(tile.textContent).toContain('Minimized');
  expect(tile.querySelector('img')).toBeNull();
  expect(document.body.textContent).toContain('A minimized window shows up for viewers once you open it.');
  tile.click();
  await flush();
  button('Start sharing').click();
  await flush();
  await flush();
  expect(api.captureThumbnail).not.toHaveBeenCalledWith('window', 12, 320);
  expect(start).toHaveBeenCalledWith('window', 12, false, 'system', 30, undefined, expect.any(Number), null, undefined);
});

const fpsButton = (value: string) =>
  Array.from(document.querySelectorAll<HTMLButtonElement>('[aria-label="Frame rate"] button')).find((b) => b.textContent === value) as HTMLButtonElement;

it('shares at 30 FPS by default, and a chosen 60 is sent and remembered', async () => {
  const start = vi.spyOn(api, 'startScreenShare').mockResolvedValue();
  mount(() => <SharePickerModal open onClose={() => {}} />);
  await flush();
  document.querySelector<HTMLElement>('[role="option"]')!.click();
  button('Start sharing').click();
  await flush();
  await flush();
  expect(start).toHaveBeenLastCalledWith('monitor', 1, false, 'system', 30, undefined, expect.any(Number), null, undefined);
  fpsButton('60').click();
  await flush();
  button('Start sharing').click();
  await flush();
  await flush();
  expect(start).toHaveBeenLastCalledWith('monitor', 1, false, 'system', 60, undefined, expect.any(Number), null, undefined);
  expect(localStorage.getItem('finchspeak.shareFps')).toBe('60');
});

it('a saved 60 is preselected, and the bitrate note is shown only for 60', async () => {
  localStorage.setItem('finchspeak.shareFps', '60');
  mount(() => <SharePickerModal open onClose={() => {}} />);
  await flush();
  expect(fpsButton('60').getAttribute('aria-pressed')).toBe('true');
  expect(fpsButton('30').getAttribute('aria-pressed')).toBe('false');
  expect(document.body.textContent).toContain('Automatic supports up to 1080p');
  fpsButton('30').click();
  await flush();
  expect(fpsButton('30').getAttribute('aria-pressed')).toBe('true');
  expect(document.body.textContent).not.toContain('Automatic supports up to 1080p');
});

it('the sharer plate shows the set frame rate, then the measured rate and bitrate', async () => {
  setSharingInfo({ label: 'DISPLAY1', audio: false, fps: 60 });
  mount(() => <SharerPill />);
  expect(document.body.textContent).toContain('Without sound · 60 fps');
  setShareStats({ sent_fps: 58.4, captured_fps: 60, encode_ms: 9, bitrate_kbps: 6900, target_fps: 60 });
  await flush();
  expect(document.body.textContent).toContain('Without sound · 58 fps · ' + formatBitrate(6900));
});

// ---- sharer plate (E2)

it('locks the choices once the start command has gone out', async () => {
  vi.spyOn(api, 'processLoopbackSupported').mockResolvedValue(true);
  let answer!: () => void;
  const start = vi.spyOn(api, 'startScreenShare').mockImplementation(() => new Promise<void>((resolve) => { answer = resolve; }));
  mount(() => <SharePickerModal open onClose={() => {}} />);
  await flush();
  const options = () => [...document.querySelectorAll<HTMLElement>('[role="option"]')];
  options()[0].click();
  button('Start sharing').click();
  options()[1].click();
  expect(options().map((option) => option.getAttribute('aria-selected'))).toEqual(['true', 'false']);
  expect(document.querySelector<HTMLFieldSetElement>('.share-options')!.disabled).toBe(true);
  expect(document.querySelector('.share-options')!.contains(shareAudioToggle())).toBe(true);
  expect(start).toHaveBeenCalledTimes(1);
  answer();
});

it('captures previews only while they can be seen, and drops one that no longer works', async () => {
  vi.useFakeTimers();
  let seen!: (entries: { isIntersecting: boolean }[]) => void;
  vi.stubGlobal('IntersectionObserver', class {
    constructor(callback: typeof seen) { seen = callback; }
    observe() {}
    disconnect() {}
  });
  vi.mocked(api.listScreenSources).mockResolvedValue({ monitors: [sources.monitors[0]], windows: [] });
  mount(() => <SharePickerModal open onClose={() => {}} />);
  await vi.advanceTimersByTimeAsync(2_500);
  const captured = () => vi.mocked(api.captureThumbnail).mock.calls.length;
  expect(captured()).toBeGreaterThanOrEqual(2);
  seen([{ isIntersecting: false }]);
  const before = captured();
  await vi.advanceTimersByTimeAsync(10_000);
  expect(captured()).toBe(before);
  vi.mocked(api.captureThumbnail).mockRejectedValue('gone');
  seen([{ isIntersecting: true }]);
  await vi.advanceTimersByTimeAsync(200);
  expect(captured()).toBe(before + 1);
  expect(document.querySelector('.source-thumb img')).not.toBeNull();
  await vi.advanceTimersByTimeAsync(1_100);
  expect(document.querySelector('.source-thumb img')).toBeNull();
  expect(document.querySelector('.source-thumb')!.textContent).toContain('No preview');
});

it('the plate says when nothing useful is captured and when nobody watches', async () => {
  setIsSharing(true);
  setSharingInfo({ label: 'Game', audio: false, fps: 60 });
  const host = mount(() => <SharerPill />);
  const stats = { sent_fps: 0, captured_fps: 0, encode_ms: 0, bitrate_kbps: 0, target_fps: 60 };
  setShareStats({ ...stats, watched: true, picture: 'waiting' });
  expect(host.textContent).toContain('Nothing has been captured yet');
  setShareStats({ ...stats, watched: true, picture: 'black' });
  expect(host.textContent).toContain('The captured picture is black');
  setShareStats({ ...stats, watched: false, picture: 'live' });
  expect(host.querySelector('.auth-banner')).toBeNull();
  expect(host.textContent).toContain('nobody is watching yet');
});

it('while you share, a plate says what and offers to stop', async () => {
  const stop = vi.spyOn(api, 'stopScreenShare').mockResolvedValue();
  setIsSharing(true);
  setSharingInfo({ label: 'DISPLAY1', audio: true, fps: 30 });
  const host = mount(() => <SharerPill />);
  expect(host.textContent).toContain('You are sharing DISPLAY1');
  expect(host.textContent).toContain('With system sound');
  button('Stop sharing').click();
  await flush();
  expect(stop).toHaveBeenCalled();
});

// ---- viewer (E3/E4)

it.each([2000, 4000, 6000, 8000, 10000, 12000])('passes %i kbps to the encoder independently of frame rate', async (rate) => {
  const start = vi.spyOn(api, 'startScreenShare').mockResolvedValue();
  mount(() => <SharePickerModal open onClose={() => {}} />);
  await flush();
  const menu = document.querySelector<HTMLElement>('[role="combobox"][aria-label="Target bitrate"]')!;
  menu.click();
  await flush();
  const choice = Array.from(document.querySelectorAll<HTMLElement>('.select-option'))
    .find(item => item.textContent?.includes(formatBitrate(rate)));
  expect(choice).toBeDefined();
  choice!.click();
  fpsButton('60').click();
  document.querySelector<HTMLElement>('[role="option"]')!.click();
  button('Start sharing').click();
  await flush();
  expect(start).toHaveBeenCalledWith('monitor', 1, false, 'system', 60, rate, expect.any(Number), null, undefined);
});

it('separates measured capture, encoding and delivery in sender diagnostics', () => {
  setSharingInfo({ label: 'DISPLAY1', audio: false, fps: 60 });
  setShareStats({ captured_fps: 60, encoded_fps: 56, sent_fps: 54, encode_ms: 8, bitrate_kbps: 4700, target_fps: 60,
    attempted_frames: 120, fresh_frames: 119, skipped_frames: 7, width: 1280, height: 720, target_bitrate_kbps: 5000, dropped_frames: 4 });
  const host = mount(() => <SharerPill />);
  const toggle = host.querySelector('summary');
  expect(toggle).not.toBeNull();
  toggle!.click();
  for (const value of ['60 fps', '56 fps', '54 fps', 'Encoder skips', '8 ms', '1280 × 720', formatBitrate(5000)]) {
    expect(host.querySelector('details')?.textContent).toContain(value);
  }
});

it('reports only the current peer’s incoming video, separate from display fps and server RTT', () => {
  vi.stubGlobal('VideoDecoder', undefined);
  setWatching({ user_id: 'carol', peer_id: 5 });
  setPingRtt(42);
  const host = mount(() => <ViewerPanel />);
  const toggle = host.querySelector<HTMLButtonElement>('[aria-label="Stream diagnostics"]');
  expect(toggle).not.toBeNull();
  toggle!.click();
  const report = { peer_id: 5, received_fps: 24, dropped_frames: 2, keyframe_requests: 1, bitrate_kbps: 3100 };
  screenHandlers['screen-viewer-stats'](report);
  screenHandlers['screen-viewer-stats']({ ...report, peer_id: 6, received_fps: 11 });
  for (const value of ['24 fps', '0 fps', '42 ms', formatBitrate(3100)]) expect(host.textContent).toContain(value);
  expect(host.textContent).not.toContain('11 fps');
  setWatching({ user_id: 'bob', peer_id: 6 });
  expect(host.textContent).not.toContain('24 fps');
});

it('keeps the active decoder and subscription when the same share is selected again', () => {
  vi.stubGlobal('VideoDecoder', undefined);
  const unsubscribe = vi.spyOn(api, 'unsubscribeScreenShare').mockResolvedValue();
  setWatching({ user_id: 'carol', peer_id: 5 });
  const host = mount(() => <ViewerPanel />);
  const canvas = host.querySelector('canvas');
  setWatching({ user_id: 'carol', peer_id: 5 });
  expect(host.querySelector('canvas')).toBe(canvas);
  expect(unsubscribe).not.toHaveBeenCalled();
});

it('FS-037 subscribes with a ready receiver and decodes an immediate first IDR', async () => {
  let ready!: () => void;
  vi.spyOn(HTMLCanvasElement.prototype, 'getContext').mockReturnValue({ drawImage: vi.fn() } as unknown as CanvasRenderingContext2D);
  const decode = vi.fn();
  vi.stubGlobal('__TAURI_INTERNALS__', {});
  vi.stubGlobal('EncodedVideoChunk', class {});
  vi.stubGlobal('VideoDecoder', class {
    static isConfigSupported = () => new Promise(done => { ready = () => done({ supported: true }); });
    state = 'configured';
    decodeQueueSize = 65;
    configure() {}
    close() {}
    decode = decode;
  });
  mount(() => <ViewerPanel />);
  const subscribed = watchShare('carol', 5);
  await flush();
  expect(core.invoke).not.toHaveBeenCalledWith('subscribe_screen_share', expect.anything());
  type SubscribeArgs = { onFrame: { onmessage(data: ArrayBuffer): void } };
  const dispatch = core.invoke as unknown as ReturnType<typeof vi.fn<(name: string, args: SubscribeArgs) => Promise<void>>>;
  dispatch.mockImplementationOnce(async (name, args) => {
    expect(name).toBe('subscribe_screen_share');
    args.onFrame.onmessage(new Uint8Array([1, 42]).buffer);
  });
  ready();
  await subscribed;
  expect(decode).toHaveBeenCalledOnce();
  expect(core.invoke).not.toHaveBeenCalledWith('request_idr_keyframe', expect.anything());
});

it('decodes a long burst but resets once when the decoder stays behind', async () => {
  const clock = vi.spyOn(performance, 'now').mockReturnValue(1_000);
  vi.spyOn(HTMLCanvasElement.prototype, 'getContext').mockReturnValue({ drawImage: vi.fn() } as unknown as CanvasRenderingContext2D);
  vi.stubGlobal('__TAURI_INTERNALS__', {});
  vi.stubGlobal('EncodedVideoChunk', class {});
  const decode = vi.fn();
  vi.stubGlobal('VideoDecoder', class {
    static isConfigSupported = async () => ({ supported: true });
    state = 'configured';
    decodeQueueSize = 0;
    configure() {}
    close() {}
    decode() { this.decodeQueueSize++; decode(); }
  });
  mount(() => <ViewerPanel />);
  await watchShare('carol', 5);
  await flush();
  const [, args] = core.invoke.mock.calls[0] as unknown as [string, { onFrame: { onmessage(data: ArrayBuffer): void } }];
  const send = (key: boolean) => args.onFrame.onmessage(new Uint8Array([Number(key), 42]).buffer);
  // A late key frame releases itself and everything that waited for it.
  for (let i = 0; i < 40; i++) send(i === 0);
  expect(decode).toHaveBeenCalledTimes(40);
  expect(core.invoke).not.toHaveBeenCalledWith('request_idr_keyframe', expect.anything());
  clock.mockReturnValue(1_300);
  send(false);
  send(false);
  expect(decode).toHaveBeenCalledTimes(40);
  const asked = () => (core.invoke.mock.calls as unknown[][]).filter(([name]) => name === 'request_idr_keyframe').length;
  expect(asked()).toBe(1);
  send(true);
  expect(decode).toHaveBeenCalledTimes(41);
});

it('follows the H.264 profile named by the stream', async () => {
  vi.spyOn(HTMLCanvasElement.prototype, 'getContext').mockReturnValue({ drawImage: vi.fn() } as unknown as CanvasRenderingContext2D);
  vi.stubGlobal('__TAURI_INTERNALS__', {});
  vi.stubGlobal('EncodedVideoChunk', class {});
  const codecs: string[] = [];
  vi.stubGlobal('VideoDecoder', class {
    static isConfigSupported = async () => ({ supported: true });
    state = 'configured';
    decodeQueueSize = 0;
    configure(config: { codec: string }) { codecs.push(config.codec); }
    close() {}
    decode() {}
  });
  mount(() => <ViewerPanel />);
  await watchShare('carol', 5);
  await flush();
  const [, args] = core.invoke.mock.calls[0] as unknown as [string, { onFrame: { onmessage(data: ArrayBuffer): void } }];
  const key = (profile: number) => args.onFrame.onmessage(new Uint8Array([1, 0, 0, 0, 1, 0x67, profile, 0, 0x2a, 1, 2, 3, 0, 0, 1, 0x65, 9]).buffer);
  key(0x64);
  key(0x64);
  key(0x4d);
  expect(codecs).toEqual(['avc1.42C033', 'avc1.64002A', 'avc1.4D002A']);
});

it.each([3, 8])('presents the latest three pictures of a %i-frame burst and resumes after idle', async count => {
  vi.useFakeTimers();
  const painted: number[] = [];
  const drawImage = (frame: VideoFrame) => painted.push(frame.timestamp);
  vi.spyOn(HTMLCanvasElement.prototype, 'getContext').mockReturnValue({ drawImage } as unknown as CanvasRenderingContext2D);
  vi.stubGlobal('EncodedVideoChunk', class {});
  vi.stubGlobal('VideoDecoder', class {
    static isConfigSupported = async () => ({ supported: true });
    state = 'configured';
    decodeQueueSize = 0;
    delivered = 0;
    constructor(private init: VideoDecoderInit) {}
    configure() {}
    close() {}
    decode() {
      const timestamp = ++this.delivered * 16667;
      this.init.output({ displayWidth: 1280, displayHeight: 720, timestamp, close() {} } as VideoFrame);
    }
  });
  vi.stubGlobal('__TAURI_INTERNALS__', {});
  mount(() => <ViewerPanel />);
  await watchShare('carol', 5);
  await vi.advanceTimersByTimeAsync(0);
  const [, args] = core.invoke.mock.calls[0] as unknown as [string, { onFrame: { onmessage(data: ArrayBuffer): void } }];
  for (let i = 0; i < count; i++) args.onFrame.onmessage(new Uint8Array([Number(i === 0), 42]).buffer);
  await vi.advanceTimersByTimeAsync(18);
  expect(painted).toEqual([(count - 2) * 16667]);
  await vi.advanceTimersByTimeAsync(50);
  expect(painted).toEqual([count - 2, count - 1, count].map(n => n * 16667));
  await vi.advanceTimersByTimeAsync(2100);
  expect(document.body.textContent).toContain('Catching up');
  expect(document.body.textContent).not.toContain('packets were lost');
  args.onFrame.onmessage(new Uint8Array([0, 42]).buffer);
  await vi.advanceTimersByTimeAsync(550);
  expect(painted.at(-1)).toBe((count + 1) * 16667);
  expect(document.body.textContent).not.toContain('Catching up');
});

it('decodes an entire recovery burst but paints only its newest picture on the next refresh', async () => {
  vi.useFakeTimers();
  const painted: number[] = [];
  let closed = 0;
  const drawImage = (picture: VideoFrame) => painted.push(picture.timestamp);
  vi.spyOn(HTMLCanvasElement.prototype, 'getContext').mockReturnValue({ drawImage } as unknown as CanvasRenderingContext2D);
  vi.stubGlobal('EncodedVideoChunk', class {});
  vi.stubGlobal('VideoDecoder', class {
    static isConfigSupported = async () => ({ supported: true });
    state = 'configured';
    decodeQueueSize = 0;
    delivered = 0;
    constructor(private init: VideoDecoderInit) {}
    configure() {}
    close() {}
    decode() {
      const timestamp = ++this.delivered;
      this.init.output({ displayWidth: 1280, displayHeight: 720, timestamp, close() { closed++; } } as VideoFrame);
    }
  });
  vi.stubGlobal('__TAURI_INTERNALS__', {});
  mount(() => <ViewerPanel />);
  await watchShare('carol', 5);
  await vi.advanceTimersByTimeAsync(0);
  const [, args] = core.invoke.mock.calls[0] as unknown as [string, { onFrame: { onmessage(data: ArrayBuffer): void } }];
  for (let i = 0; i < 65; i++) args.onFrame.onmessage(new Uint8Array([Number(i === 0), 42]).buffer);
  await vi.advanceTimersByTimeAsync(40);
  expect(painted).toEqual([65]);
  expect(closed).toBe(65);
  // A visible event without a preceding playback suspension needs no IDR.
  document.dispatchEvent(new Event('visibilitychange'));
  expect(core.invoke).not.toHaveBeenCalledWith('request_idr_keyframe', expect.anything());
  const hidden = vi.spyOn(document, 'hidden', 'get').mockReturnValue(true);
  document.dispatchEvent(new Event('visibilitychange'));
  await vi.advanceTimersByTimeAsync(10_000);
  hidden.mockRestore();
  expect(core.invoke).not.toHaveBeenCalledWith('request_idr_keyframe', expect.anything());
  document.dispatchEvent(new Event('visibilitychange'));
  expect(core.invoke).toHaveBeenCalledWith('request_idr_keyframe', { targetPeerId: 5 });
});

it('marks a live picture as interrupted on frame loss, then clears the warning on recovery', async () => {
  vi.useFakeTimers();
  vi.spyOn(HTMLCanvasElement.prototype, 'getContext').mockReturnValue({ drawImage: () => {} } as unknown as CanvasRenderingContext2D);
  vi.stubGlobal('VideoDecoder', class {
    static isConfigSupported = async () => ({ supported: true });
    constructor(init: VideoDecoderInit) {
      init.output({ displayWidth: 1280, displayHeight: 720, close() {} } as VideoFrame);
    }
    configure() {}
    close() {}
  });
  setWatching({ user_id: 'carol', peer_id: 5 });
  const host = mount(() => <ViewerPanel />);
  await vi.advanceTimersByTimeAsync(500);
  expect(host.textContent).toContain('Stable video');
  const report = { peer_id: 5, received_fps: 24, dropped_frames: 2, keyframe_requests: 1, bitrate_kbps: 3100 };
  screenHandlers['screen-viewer-stats'](report);
  expect(host.textContent).toContain('Video interruptions');
  screenHandlers['screen-viewer-stats']({ ...report, dropped_frames: 0, keyframe_requests: 0 });
  expect(host.textContent).toContain('Stable video');
});

it('offers a floating view and reversible fullscreen even without native APIs', async () => {
  vi.stubGlobal('VideoDecoder', undefined);
  setWatching({ user_id: 'carol', peer_id: 5 });
  const host = mount(() => <ViewerPanel />);
  const pip = host.querySelector<HTMLButtonElement>('[aria-label="Picture in picture"]');
  expect(pip).not.toBeNull();
  pip!.click();
  await flush();
  expect(pip!.getAttribute('aria-pressed')).toBe('true');
  host.querySelector<HTMLButtonElement>('[aria-label="Full screen"]')!.click();
  await flush();
  expect(host.querySelector('.viewer.is-fullscreen')).not.toBeNull();
  expect(pip!.getAttribute('aria-pressed')).toBe('false');
  document.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape' }));
  expect(host.querySelector('.viewer.is-fullscreen')).toBeNull();
});

it('without H.264 support the viewer says why, offers the details, and never shows a black box', async () => {
  vi.stubGlobal('VideoDecoder', undefined);
  setWatching({ user_id: 'carol', peer_id: 5 });
  const host = mount(() => <ViewerPanel />);
  await flush();
  await new Promise((resolve) => setTimeout(resolve, 600));
  expect(host.textContent).toContain('This computer cannot play the video');
  expect(host.textContent).toContain('Copy details');
});

it('a viewer that waits for its first picture says so and asks the sharer for a key frame', async () => {
  class FakeDecoder {
    static isConfigSupported = async () => ({ supported: true });
    state = 'configured';
    configure() {}
    close() { this.state = 'closed'; }
  }
  vi.stubGlobal('VideoDecoder', FakeDecoder);
  setWatching({ user_id: 'carol', peer_id: 5 });
  const host = mount(() => <ViewerPanel />);
  await flush();
  expect(host.textContent).toContain('Waiting for the first picture…');
  expect(host.textContent).toContain('Carol');
  await new Promise((resolve) => setTimeout(resolve, 1600));
  expect(core.invoke).toHaveBeenCalledWith('request_idr_keyframe', { targetPeerId: 5 });
  expect(core.invoke).not.toHaveBeenCalledWith('subscribe_screen_share', expect.anything());
});

it('Stop watching leaves the share', async () => {
  vi.stubGlobal('VideoDecoder', undefined);
  const unsubscribe = vi.spyOn(api, 'unsubscribeScreenShare').mockResolvedValue();
  setWatching({ user_id: 'carol', peer_id: 5 });
  mount(() => <ViewerPanel />);
  await flush();
  button('Stop watching').click();
  await flush();
  expect(unsubscribe).toHaveBeenCalledWith('carol', 5, expect.any(Number));
});

it('an ended share says why for each reason, and Back to the room closes it', () => {
  const cases = [
    ['stopped', 'Carol stopped sharing'],
    ['left', 'Carol left the room'],
    ['disconnected', 'Carol lost the connection'],
    ['room-closed', 'The voice room was closed'],
  ] as const;
  for (const [reason, headline] of cases) {
    setEndedShare({ user_id: 'carol', peer_id: 5, name: 'Carol', reason });
    const host = mount(() => <EndedPanel />);
    expect(host.textContent).toContain(headline);
    button('Back to the room').click();
    expect(endedShare()).toBeNull();
    dispose?.();
    document.body.innerHTML = '';
  }
});

it('an ended screen closes itself after ten seconds', () => {
  vi.useFakeTimers();
  setEndedShare({ user_id: 'carol', peer_id: 5, name: 'Carol', reason: 'stopped' });
  mount(() => <EndedPanel />);
  vi.advanceTimersByTime(9_900);
  expect(endedShare()).not.toBeNull();
  vi.advanceTimersByTime(200);
  expect(endedShare()).toBeNull();
});

it('shows a monitor as DISPLAY1, not as a device path', () => {
  expect(monitorName(String.raw`\\.\DISPLAY1`)).toBe('DISPLAY1');
  expect(monitorName('Built-in display')).toBe('Built-in display');
});

it('process loopback shares sound by default without an amber warning', async () => {
  vi.spyOn(api, 'processLoopbackSupported').mockResolvedValue(true);
  const start = vi.spyOn(api, 'startScreenShare').mockResolvedValue();
  mount(() => <SharePickerModal open onClose={() => {}} />);
  await flush();
  expect(shareAudioToggle().getAttribute('aria-checked')).toBe('true');
  expect(localStorage.getItem('finchspeak.shareAudio')).toBeNull();
  expect(document.body.textContent).toContain('Everything your computer plays goes out with the picture, except voices from FinchSpeak.');
  expect(document.querySelector('.auth-banner.amber')).toBeNull();
  fpsButton('60').click();
  document.querySelector<HTMLElement>('[role="option"]')!.click();
  button('Start sharing').click();
  await flush();
  expect(start).toHaveBeenCalledWith('monitor', 1, true, 'system', 60, undefined, expect.any(Number), null, undefined);
});

it('stores an explicit choice to turn off the default audio', async () => {
  vi.spyOn(api, 'processLoopbackSupported').mockResolvedValue(true);
  mount(() => <SharePickerModal open onClose={() => {}} />);
  await flush();
  shareAudioToggle().click();
  expect(shareAudioToggle().getAttribute('aria-checked')).toBe('false');
  expect(localStorage.getItem('finchspeak.shareAudio')).toBe('0');
});

it.each([
  { supported: true, stored: '0', checked: 'false' },
  { supported: false, stored: '1', checked: 'true' },
])('reads stored audio choice $stored when reopening (loopback support: $supported)', async ({ supported, stored, checked }) => {
  vi.spyOn(api, 'processLoopbackSupported').mockResolvedValue(supported);
  const [open, setOpen] = createSignal(true);
  mount(() => <SharePickerModal open={open()} onClose={() => setOpen(false)} />);
  await flush();
  button('Cancel').click();
  localStorage.setItem('finchspeak.shareAudio', stored);
  setOpen(true);
  await flush();
  expect(shareAudioToggle().getAttribute('aria-checked')).toBe(checked);
});

it('ignores a loopback check from an earlier opening', async () => {
  let resolveFirstCheck!: (supported: boolean) => void;
  const firstCheck = new Promise<boolean>((resolve) => { resolveFirstCheck = resolve; });
  vi.spyOn(api, 'processLoopbackSupported').mockReturnValueOnce(firstCheck).mockResolvedValue(false);
  const [open, setOpen] = createSignal(true);
  mount(() => <SharePickerModal open={open()} onClose={() => setOpen(false)} />);
  await flush();
  expect(button('Start sharing').disabled).toBe(true);
  button('Cancel').click();
  setOpen(true);
  await flush();
  document.querySelector<HTMLElement>('[role="option"]')!.click();
  expect(button('Start sharing').disabled).toBe(false);
  resolveFirstCheck(true);
  await flush();
  expect(shareAudioToggle().getAttribute('aria-checked')).toBe('false');
  expect(document.body.textContent).toContain('Everything your speakers play goes out with the picture.');
});

it('warns about runtime device fallback while the share is active', () => {
  setSharingInfo({ label: 'DISPLAY1', audio: true, fps: 30 });
  setScreenAudioSource('device');
  mount(() => <SharerPill />);
  expect(document.querySelector('.auth-banner.amber')?.textContent).toContain('people in the room will hear themselves with a delay');
  setScreenAudioSource('all-except-self');
  expect(document.querySelector('.auth-banner.amber')).toBeNull();
});

it('FS-048 explains process-tree audio in English and Russian before sharing', async () => {
  vi.spyOn(api, 'processLoopbackSupported').mockResolvedValue(true);
  const start = vi.spyOn(api, 'startScreenShare').mockResolvedValue();
  mount(() => <SharePickerModal open onClose={() => {}} />);
  await flush();
  expect(button('Application audio')).toBeUndefined();
  button('Windows').click();
  await flush();
  (document.querySelector('[role="option"]') as HTMLElement).click();
  await flush();
  expect(button('Whole computer').getAttribute('aria-pressed')).toBe('true');
  button('Application audio').click();
  await flush();
  expect(button('Application audio').getAttribute('aria-pressed')).toBe('true');
  expect(document.body.textContent).toContain('Audio from the application and its child processes. Other windows and tabs may be heard.');
  setPrefs({ ...DEFAULT_PREFS, appearance: { ...DEFAULT_PREFS.appearance, language: 'ru' } });
  expect(document.body.textContent).toContain('Звук приложения и его дочерних процессов. Могут быть слышны другие окна и вкладки.');
  setPrefs({ ...DEFAULT_PREFS, appearance: { ...DEFAULT_PREFS.appearance, language: 'en' } });
  expect(document.body.textContent).not.toContain('Everything your computer plays goes out with the picture');
  button('Start sharing').click();
  await flush();
  expect(start).toHaveBeenCalledWith('window', 9, true, 'window', 30, undefined, expect.any(Number), null, undefined);
});

it('does not offer window scope on unsupported Windows', async () => {
  vi.spyOn(api, 'processLoopbackSupported').mockResolvedValue(false);
  mount(() => <SharePickerModal open onClose={() => {}} />);
  await flush();
  shareAudioToggle().click();
  button('Windows').click();
  await flush();
  (document.querySelector('[role="option"]') as HTMLElement).click();
  await flush();
  expect(button('Application audio')).toBeUndefined();
});
