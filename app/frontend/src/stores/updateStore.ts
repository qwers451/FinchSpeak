import { createSignal } from 'solid-js';
import { api, type ClientUpdate, type UpdateProgress } from '../services/api';
import { pushToast } from '../ui';
import { t } from '../i18n';

type Stage = 'available' | 'downloading' | 'ready' | 'failed' | 'installing';
const [offer, setOffer] = createSignal<ClientUpdate | null>(null);
export const availableUpdate = offer;
export const [updateStage, setStage] = createSignal<Stage>('available');
export const [updateProgress, setProgress] = createSignal<UpdateProgress>();
const FIRST_CHECK_MS = 15_000;
const CHECK_EVERY_MS = 24 * 60 * 60 * 1000;
const announced = new Set<string>();
let checking: Promise<ClientUpdate | null> | undefined;

export function setAvailableUpdate(update: ClientUpdate | null) {
  if (!update || update.version !== offer()?.version || update.installed !== offer()?.installed) {
    setStage('available');
    setProgress(undefined);
  }
  setOffer(update);
}

export async function prepareAvailable() {
  const update = offer();
  if (!update || !['available', 'failed'].includes(updateStage())) return;
  setProgress(undefined);
  setStage('downloading');
  try {
    await api.prepareUpdate(update.version, progress => {
      if (offer() === update && updateStage() === 'downloading') setProgress(progress);
    });
    if (offer() === update) setStage('ready');
  } catch (err) {
    if (offer() === update) setStage('failed');
    console.warn('update preparation failed', err);
  }
}

/** Scheduled and manual checks share a single operation, including preparation. */
export function refreshUpdate(): Promise<ClientUpdate | null> {
  if (checking) return checking;
  if (['installing', 'downloading'].includes(updateStage())) return Promise.resolve(offer());
  checking = api.checkUpdate().then(async found => {
    setAvailableUpdate(found);
    if (found?.installed && updateStage() !== 'ready') await prepareAvailable();
    return found;
  }).finally(() => { checking = undefined; });
  return checking;
}

export async function restartForUpdate() {
  const found = offer();
  if (!found || updateStage() !== 'ready' || checking) return;
  setStage('installing');
  try {
    await api.installUpdate(found.version, !!found.installed);
  } catch (err) {
    setStage('failed');
    pushToast({ kind: 'error', title: t('The update was not installed'), text: String(err).replace(/^Error:\s*/, '') });
  }
}

async function check() {
  try {
    const found = await refreshUpdate();
    if (found && !announced.has(found.version) && updateStage() !== 'failed') {
      announced.add(found.version);
      pushToast({
        kind: 'info',
        title: t('FinchSpeak {version} is available', { version: found.version }),
        text: found.installed ? t('Ready to restart when you are.') : t('Install it from Settings → Keys and about.'),
      });
    }
  } catch (err) {
    console.warn('update check failed', err);
  }
}

export function startUpdateChecks(): () => void {
  let interval: ReturnType<typeof setInterval> | undefined;
  const first = setTimeout(() => {
    void check();
    interval = setInterval(() => void check(), CHECK_EVERY_MS);
  }, FIRST_CHECK_MS);
  return () => {
    clearTimeout(first);
    if (interval !== undefined) clearInterval(interval);
  };
}
