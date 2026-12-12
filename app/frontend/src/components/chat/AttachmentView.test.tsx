import { render } from 'solid-js/web';
import { afterEach, expect, it, vi } from 'vitest';
import { api } from '../../services/api';
import type { DownloadProgress } from '../../services/api';
import type { AttachmentInfo } from '../../types';
import { Attachments } from './AttachmentView';

const file = (id: string, attributes: Partial<AttachmentInfo> = {}): AttachmentInfo => ({
  id, filename: 'picture.jpg', size_bytes: 8, content_type: 'image/jpeg',
  url: `/api/files/${id}`, ...attributes,
});
const jpeg = () => Uint8Array.of(0xff, 0xd8, 0xff, 0xe0).buffer;
let dispose: (() => void) | undefined;

function mount(attachment: AttachmentInfo) {
  const host = document.createElement('div');
  document.body.append(host);
  dispose = render(() => <Attachments attachments={[attachment]} />, host);
  return host;
}

afterEach(() => {
  dispose?.();
  document.body.replaceChildren();
  vi.restoreAllMocks();
});

it('uses the JPEG MIME type for a JPEG thumbnail', async () => {
  vi.spyOn(api, 'downloadThumb').mockResolvedValue(jpeg());
  const create = vi.spyOn(URL, 'createObjectURL').mockReturnValue('blob:jpeg-preview');
  const host = mount(file('jpeg-thumb', { has_thumb: true, width: 900, height: 600 }));
  await vi.waitFor(() => expect(host.querySelector('img')?.src).toBe('blob:jpeg-preview'));
  expect(create.mock.calls[0]?.[0]).toMatchObject({ type: 'image/jpeg' });
});

it('opens an old image without a thumbnail and falls back to a file if it cannot decode', async () => {
  vi.spyOn(api, 'downloadFile').mockResolvedValue(jpeg());
  vi.spyOn(URL, 'createObjectURL').mockReturnValue('blob:old-image');
  const host = mount(file('old-image', { has_thumb: false }));
  await vi.waitFor(() => expect(host.querySelector('img')?.src).toBe('blob:old-image'));
  host.querySelector<HTMLButtonElement>('[aria-label="Open picture.jpg"]')?.click();
  await vi.waitFor(() => expect(document.querySelector('.img-viewer img')?.getAttribute('src')).toBe('blob:old-image'));
  host.querySelector('img')?.dispatchEvent(new Event('error'));
  expect(host.querySelector('[aria-label="Download picture.jpg"]')).toBeTruthy();
});

it('uses the original after a thumbnail request fails', async () => {
  vi.spyOn(api, 'downloadThumb').mockRejectedValue(new Error('Preview not found'));
  vi.spyOn(api, 'downloadFile').mockResolvedValue(jpeg());
  vi.spyOn(URL, 'createObjectURL').mockReturnValue('blob:original');
  const host = mount(file('missing-thumb', { has_thumb: true }));
  await vi.waitFor(() => expect(host.querySelector('img')?.src).toBe('blob:original'));
});

it('waits for the user before fetching a large original that has no thumbnail', async () => {
  const load = vi.spyOn(api, 'downloadFile').mockResolvedValue(jpeg());
  vi.spyOn(URL, 'createObjectURL').mockReturnValue('blob:large-image');
  const host = mount(file('large-image', { size_bytes: 20 * 1024 * 1024 }));
  const open = () => host.querySelector<HTMLButtonElement>('[aria-label="Open picture.jpg"]');
  await vi.waitFor(() => expect(open()?.disabled).toBe(false));
  expect(load).not.toHaveBeenCalled();
  open()?.click();
  await vi.waitFor(() => expect(document.querySelector('.img-viewer img')?.getAttribute('src')).toBe('blob:large-image'));
  expect(load).toHaveBeenCalledTimes(1);
});

it('shows actual download progress, blocks duplicate clicks and allows retry after an error', async () => {
  let rejectDownload: (reason: Error) => void = () => {};
  let reportLate: ((progress: DownloadProgress) => void) | undefined;
  const download = vi.spyOn(api, 'downloadFile').mockImplementation((_id, onProgress) => {
    reportLate = onProgress;
    onProgress?.({ received: 2, total: 8 });
    return new Promise((_resolve, reject) => { rejectDownload = reject; });
  });
  const host = mount(file('archive', { filename: 'archive.zip', content_type: 'application/zip' }));
  const button = () => host.querySelector<HTMLButtonElement>('[aria-label="Download archive.zip"]')!;
  button().click();
  expect(host.querySelector('progress')?.value).toBe(25);
  expect(button().disabled).toBe(true);
  button().click();
  expect(download).toHaveBeenCalledTimes(1);
  rejectDownload(new Error('Disconnected'));
  await vi.waitFor(() => expect(button().disabled).toBe(false));
  reportLate?.({ received: 8, total: 8 });
  expect(button().disabled).toBe(false);
  button().click();
  expect(download).toHaveBeenCalledTimes(2);
  rejectDownload(new Error('Done'));
  await vi.waitFor(() => expect(button().disabled).toBe(false));
});

it('opens outside the chat, zooms, resets to actual size and skips files with arrow keys', async () => {
  vi.spyOn(api, 'downloadFile').mockResolvedValue(jpeg());
  vi.spyOn(URL, 'createObjectURL').mockReturnValue('blob:zoom');
  const host = document.createElement('div');
  document.body.append(host);
  const items = [file('zoom1'), file('skip', { content_type: 'text/plain', filename: 'skip.txt' }), file('zoom2', { filename: 'next.jpg' })];
  dispose = render(() => <Attachments attachments={items} />, host);
  await vi.waitFor(() => expect(host.querySelector('img')).toBeTruthy());
  host.querySelector<HTMLButtonElement>('.img-thumb')!.click();
  await vi.waitFor(() => expect(document.querySelector('.img-viewer img')).toBeTruthy());
  expect(host.querySelector('[role=dialog]')).toBeNull();
  const image = document.querySelector<HTMLImageElement>('.img-viewer img')!;
  Object.defineProperties(image, { naturalWidth: { value: 1600 }, naturalHeight: { value: 1000 } });
  Object.defineProperties(image.parentElement!, { clientWidth: { value: 800 }, clientHeight: { value: 200 } });
  image.dispatchEvent(new Event('load'));
  expect(image.style.width).toBe('320px');
  image.dispatchEvent(new WheelEvent('wheel', { bubbles: true, deltaY: -120 }));
  expect(parseFloat(image.style.width)).toBeGreaterThan(320);
  image.dispatchEvent(new MouseEvent('dblclick', { bubbles: true }));
  expect(image.style.width).toBe('1600px');
  const stage = image.parentElement!;
  stage.setPointerCapture = vi.fn();
  stage.dispatchEvent(new PointerEvent('pointerdown', { bubbles: true, pointerId: 1, clientX: 20 }));
  stage.dispatchEvent(new PointerEvent('pointermove', { bubbles: true, pointerId: 1, clientX: 920 }));
  expect(image.style.transform).toBe('translate(400px, 0px)');
  document.activeElement!.dispatchEvent(new KeyboardEvent('keydown', { bubbles: true, key: 'ArrowRight' }));
  await vi.waitFor(() => expect(document.querySelector('.img-viewer img')?.getAttribute('alt')).toBe('next.jpg'));
  expect(document.querySelector('[aria-label="Download next.jpg"]')).toBeTruthy();
  document.activeElement!.dispatchEvent(new KeyboardEvent('keydown', { bubbles: true, key: 'Escape' }));
  expect(document.querySelector('.img-viewer')).toBeNull();
});
