import { expect, it, vi } from 'vitest';
import { render } from 'solid-js/web';
import { api } from '../services/api';
import { setIsSharing } from '../stores/screenState';
import { refreshUpdate, setAvailableUpdate } from '../stores/updateStore';
import { UpdateAction } from './UpdateAction';

it('can show an unknown download size and waits until sharing ends to enable restart', async () => {
  let finish!: () => void;
  let report!: Parameters<typeof api.prepareUpdate>[1];
  vi.spyOn(api, 'checkUpdate').mockResolvedValue({ version: '10.0.0', notes: '', installed: true });
  vi.spyOn(api, 'prepareUpdate').mockImplementation((_version, progress) => new Promise<void>(resolve => {
    report = progress;
    finish = resolve;
  }));
  const install = vi.spyOn(api, 'installUpdate').mockResolvedValue();
  const host = document.createElement('div');
  document.body.append(host);
  const dispose = render(() => <UpdateAction />, host);
  try {
    const checking = refreshUpdate();
    await vi.waitFor(() => expect(report).toBeDefined());
    expect(host.querySelector('progress')?.hasAttribute('value')).toBe(false);
    report({ downloaded: 350, total: 500 });
    expect(host.querySelector('progress')?.getAttribute('value')).toBe('70');
    setIsSharing(true);
    finish();
    await checking;
    expect(host.querySelector('button')?.disabled).toBe(true);
    expect(install).not.toHaveBeenCalled();
    setIsSharing(false);
    host.querySelector('button')!.click();
    expect(install).toHaveBeenCalledWith('10.0.0', true);
  } finally {
    dispose();
    host.remove();
    setIsSharing(false);
    setAvailableUpdate(null);
    vi.restoreAllMocks();
  }
});
