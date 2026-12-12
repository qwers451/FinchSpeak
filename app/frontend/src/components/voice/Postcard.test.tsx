import { render } from 'solid-js/web';
import { afterEach, expect, it, vi } from 'vitest';
import { setCurrentUser } from '../../stores/authStore';
import { api } from '../../services/api';
import { activeChannel, setActiveChannel, setChannels } from '../../stores/chatStore';
import { setActiveVoiceChannel, setVoiceParticipants } from '../../stores/voiceStore';
import { setPrefs, DEFAULT_PREFS } from '../../stores/settingsStore';
import { Postcard } from './Postcard';

const room = { id: 'home', short_id: 1, name: 'Ski lodge', channel_type: 'voice' as const, position: 0, bitrate_kbps: 64 };
const text = { ...room, id: 'photos', channel_type: 'text' as const, name: 'Photos' };
let dispose: () => void;
afterEach(() => {
  dispose?.();
  document.body.innerHTML = '';
  vi.restoreAllMocks();
});

function open() {
  setPrefs({ ...DEFAULT_PREFS, appearance: { ...DEFAULT_PREFS.appearance, language: 'en' } });
  setCurrentUser({ id: 'me', username: 'me', display_name: 'Myself', role: 'member' });
  setActiveChannel(room);
  setChannels([room, text]);
  setActiveVoiceChannel(room);
  setVoiceParticipants([{ user_id: 'p', username: 'Pat', peer_id: 2, channel_id: 'home' },
    { user_id: 'p', username: 'Pat', peer_id: 4, channel_id: 'home' },
    { user_id: 'x', username: 'Other', peer_id: 3, channel_id: 'else' }]);
  dispose = render(() => <Postcard />, document.body);
  document.querySelector<HTMLButtonElement>('button')!.click();
}

it('previews this room only, saves locally and sends only on explicit request', async () => {
  const fillText = mockCanvas();
  const upload = vi.spyOn(api, 'uploadFile').mockRejectedValueOnce(Error('offline')).mockResolvedValue({ id: 'file' });
  const send = vi.spyOn(api, 'sendTextMessage').mockResolvedValue();
  const save = vi.spyOn(HTMLAnchorElement.prototype, 'click').mockImplementation(() => {});
  open();
  const button = (label: string) => [...document.querySelectorAll('button')].find(b => b.textContent === label)!;
  await vi.waitFor(() => expect(button('Save PNG').disabled).toBe(false));
  const labels = fillText.mock.calls.map(args => args[0]);
  expect(labels.filter(label => label === 'Pat')).toHaveLength(1);
  expect(labels).toContain('Myself');
  expect(labels).toContain('Ski lodge');
  expect(labels).not.toContain('Other');
  expect(labels.some(s => s.includes(new Date().getFullYear()))).toBe(true);
  button('Save PNG').click();
  expect(save).toHaveBeenCalledOnce();
  expect(upload).not.toHaveBeenCalled();
  expect(button('Send').disabled).toBe(true);
  const select = document.querySelector('select')!;
  expect([...select.options].map(o => o.value)).toEqual(['', 'photos']);
  select.value = 'photos';
  select.dispatchEvent(new Event('change', { bubbles: true }));
  expect(send).not.toHaveBeenCalled();
  button('Send').click();
  await vi.waitFor(() => expect(document.querySelector('[role=alert]')).toBeTruthy());
  expect(send).not.toHaveBeenCalled();
  button('Send').click();
  button('Send').click();
  await vi.waitFor(() => expect(send).toHaveBeenCalledOnce());
  expect(send).toHaveBeenCalledWith('photos', '', ['file'], expect.any(String));
  expect(activeChannel()?.id).toBe('home');
  setActiveVoiceChannel(null);
  expect(document.querySelector('[role=dialog]')).toBeNull();
});

it('reports a missing canvas without uploading anything', async () => {
  vi.spyOn(HTMLCanvasElement.prototype, 'getContext').mockReturnValue(null);
  const upload = vi.spyOn(api, 'uploadFile');
  open();
  await vi.waitFor(() => expect(document.querySelector('[role=alert]')).toBeTruthy());
  expect(upload).not.toHaveBeenCalled();
});

it('shortens long labels without distorting type', async () => {
  const fill = mockCanvas();
  const { paintPostcard } = await import('./postcardArt');
  await paintPostcard(document.createElement('canvas'), {
    title: 'NY', date: '2026', room: 'Room'.repeat(30), guests: [{ id: 'a', name: 'Alice'.repeat(30) }],
  });
  expect(fill.mock.calls.filter(([s]) => s.endsWith('…'))).toHaveLength(2);
});

function mockCanvas() {
  const fillText = vi.fn();
  const context = new Proxy({ fillText, measureText: (s: string) => ({ width: s.length * 20 }), createLinearGradient: () => ({ addColorStop: vi.fn() }) },
    { get: (target, key) => Reflect.get(target, key) ?? vi.fn() });
  vi.spyOn(HTMLCanvasElement.prototype, 'getContext').mockReturnValue(context as unknown as CanvasRenderingContext2D);
  vi.spyOn(HTMLCanvasElement.prototype, 'toBlob').mockImplementation(cb => cb(new Blob(['PNG'])));
  return fillText;
}
it.each(['account', 'channel'])('does not post if the %s changes during upload', async change => {
  mockCanvas();
  let resolve!: (value: { id: string }) => void;
  const upload = vi.spyOn(api, 'uploadFile').mockImplementation(() => new Promise(done => { resolve = done; }));
  const send = vi.spyOn(api, 'sendTextMessage').mockResolvedValue();
  open();
  const select = document.querySelector('select')!;
  select.value = 'photos';
  select.dispatchEvent(new Event('change', { bubbles: true }));
  const button = document.querySelector<HTMLButtonElement>('.postcard .primary')!;
  await vi.waitFor(() => expect(button.disabled).toBe(false));
  button.click();
  await vi.waitFor(() => expect(upload).toHaveBeenCalledOnce());
  if (change === 'account') setCurrentUser(null);
  else setChannels([room]);
  resolve({ id: 'file' });
  await new Promise(done => setTimeout(done, 0));
  expect(send).not.toHaveBeenCalled();
});
