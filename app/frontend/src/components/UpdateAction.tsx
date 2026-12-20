import { Show } from 'solid-js';
import { t } from '../i18n';
import { Icon } from '../ui/Icon';
import { isSharing } from '../stores/screenState';
import { activeVoiceChannel } from '../stores/voiceStore';
import { availableUpdate, prepareAvailable, restartForUpdate, updateProgress, updateStage } from '../stores/updateStore';

export function UpdateAction() {
  const busy = () => activeVoiceChannel() != null || isSharing();
  const blocked = () => updateStage() === 'ready' && busy();
  const percent = () => {
    const progress = updateProgress();
    return progress?.total ? Math.min(100, Math.floor(progress.downloaded * 100 / progress.total)) : undefined;
  };
  const label = () => {
    switch (updateStage()) {
      case 'available': return t('Download update');
      case 'downloading': {
        const value = percent();
        if (value === undefined) return t('Downloading update…');
        return value === 100 ? t('Checking update…') : t('Downloading update · {value}%', { value });
      }
      case 'failed': return t('Retry update');
      case 'installing': return t('Starting update…');
      case 'ready':
        if (blocked()) return t('Update ready after leaving voice');
        return availableUpdate()?.installed ? t('Restart and update') : t('Open installer');
    }
  };
  return (
    <Show when={availableUpdate()}>
      {found => <div class="client-update" onDblClick={event => event.stopPropagation()}>
        <Show when={updateStage() === 'downloading' || updateStage() === 'installing'}
          fallback={<button type="button" disabled={blocked()} title={blocked() ? t('Leave voice and stop sharing to update.') : `FinchSpeak ${found().version}`}
            onClick={() => {
              if (updateStage() === 'ready') {
                if (!busy()) void restartForUpdate();
              } else void prepareAvailable();
            }}>
            <Icon name={updateStage() === 'ready' ? 'refresh' : 'dl'} size="sm" />
            {label()}
          </button>}>
          <span role="status">
            <Show when={updateStage() === 'downloading'}>
              <Show when={percent() !== undefined} fallback={<progress aria-label={t('Downloading update…')} />}>
                <progress max={100} value={percent() ?? 0} aria-label={t('Downloading update…')} />
              </Show>
            </Show>
            {label()}
          </span>
        </Show>
      </div>}
    </Show>
  );
}
