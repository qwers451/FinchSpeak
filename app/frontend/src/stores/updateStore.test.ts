import { afterEach, beforeEach, expect, it, vi } from 'vitest';

const checkUpdate = vi.hoisted(() => vi.fn());
const toast = vi.hoisted(() => vi.fn());
const prepareUpdate = vi.hoisted(() => vi.fn());
const installUpdate = vi.hoisted(() => vi.fn());
vi.mock('../services/api', () => ({ api: { checkUpdate, prepareUpdate, installUpdate } }));
vi.mock('../ui', () => ({ pushToast: toast }));

import { availableUpdate, setAvailableUpdate, startUpdateChecks, updateStage, updateProgress, refreshUpdate, prepareAvailable, restartForUpdate } from './updateStore';

const FIRST_MS = 15_000;
const DAY_MS = 24 * 60 * 60 * 1000;
let stop: (() => void) | undefined;

beforeEach(() => {
  vi.useFakeTimers();
  checkUpdate.mockReset().mockResolvedValue(null);
  toast.mockReset();
  prepareUpdate.mockReset().mockResolvedValue(undefined);
  installUpdate.mockReset().mockResolvedValue(undefined);
  setAvailableUpdate(null);
});
afterEach(() => {
  stop?.();
  stop = undefined;
  vi.useRealTimers();
});

it('does not check before 15 seconds and checks once at 15 seconds', async () => {
  stop = startUpdateChecks();
  await vi.advanceTimersByTimeAsync(FIRST_MS - 1);
  expect(checkUpdate).not.toHaveBeenCalled();
  await vi.advanceTimersByTimeAsync(1);
  expect(checkUpdate).toHaveBeenCalledTimes(1);
});

it('checks again 24 hours after the first check', async () => {
  stop = startUpdateChecks();
  await vi.advanceTimersByTimeAsync(FIRST_MS);
  await vi.advanceTimersByTimeAsync(DAY_MS - 1);
  expect(checkUpdate).toHaveBeenCalledTimes(1);
  await vi.advanceTimersByTimeAsync(1);
  expect(checkUpdate).toHaveBeenCalledTimes(2);
});

it('shows one toast per version', async () => {
  checkUpdate.mockResolvedValue({ version: '9.9.9', notes: 'n' });
  stop = startUpdateChecks();
  await vi.advanceTimersByTimeAsync(FIRST_MS);
  await vi.advanceTimersByTimeAsync(DAY_MS);
  expect(checkUpdate).toHaveBeenCalledTimes(2);
  expect(toast).toHaveBeenCalledTimes(1);
  expect(availableUpdate()?.version).toBe('9.9.9');
});

it('stays silent when a check fails and stops when disposed', async () => {
  const warn = vi.spyOn(console, 'warn').mockImplementation(() => {});
  checkUpdate.mockRejectedValue(new Error('offline'));
  stop = startUpdateChecks();
  await vi.advanceTimersByTimeAsync(FIRST_MS);
  expect(toast).not.toHaveBeenCalled();
  expect(warn).toHaveBeenCalled();
  stop();
  await vi.advanceTimersByTimeAsync(DAY_MS);
  expect(checkUpdate).toHaveBeenCalledTimes(1);
  warn.mockRestore();
});
it('prepares the release once, shows progress and waits for a click to restart', async () => {
  let finish!: () => void;
  checkUpdate.mockResolvedValue({ version: '10.0.0', notes: 'fixes', installed: true });
  prepareUpdate.mockImplementationOnce((_v, report) => new Promise<void>(resolve => {
    finish = resolve;
    report({ downloaded: 42, total: 100 });
  }));
  const first = refreshUpdate();
  await vi.advanceTimersByTimeAsync(1);
  expect(updateStage()).toBe('downloading');
  expect(updateProgress()?.downloaded).toBe(42);
  const again = refreshUpdate();
  finish();
  await Promise.all([first, again]);
  expect(prepareUpdate).toHaveBeenCalledTimes(1);
  expect(updateStage()).toBe('ready');
  expect(installUpdate).not.toHaveBeenCalled();
  await refreshUpdate();
  expect(prepareUpdate).toHaveBeenCalledTimes(1);
  await Promise.all([restartForUpdate(), restartForUpdate()]);
  expect(installUpdate).toHaveBeenCalledTimes(1);
  expect(installUpdate).toHaveBeenCalledWith('10.0.0', true);
});

it('allows retry after a failed download and never installs an unverified file', async () => {
  checkUpdate.mockResolvedValue({ version: '10.0.1', notes: '', installed: true });
  prepareUpdate.mockRejectedValueOnce(new Error('offline'));
  await refreshUpdate();
  expect(updateStage()).toBe('failed');
  await restartForUpdate();
  expect(installUpdate).not.toHaveBeenCalled();
  await prepareAvailable();
  expect(updateStage()).toBe('ready');
});

it('does not turn a portable copy into a background install', async () => {
  checkUpdate.mockResolvedValue({ version: '10.0.2', notes: '', installed: false });
  await refreshUpdate();
  expect(prepareUpdate).not.toHaveBeenCalled();
  expect(updateStage()).toBe('available');
});
