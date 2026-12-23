import { Show } from 'solid-js';
import { screenAudioSource, sharingInfo, stopSharing } from '../../stores/screenStore';
import { shareStats, stoppingShare } from '../../stores/screenState';
import { Button, Icon } from '../../ui';
import { formatBitrate, formatNumber, t, unit } from '../../i18n';
import './stream.css';

/** E2: while you share, a plate at the top of the room says so and stops it. */
export function SharerPill() {
  const status = (info: { audio: boolean; fps: 30 | 60 }) => {
    const stats = shareStats();
    if (stats?.watched === false) return info.audio ? t('With system sound · nobody is watching yet') : t('Without sound · nobody is watching yet');
    if (stats) {
      const fps = Math.round(stats.sent_fps);
      const bitrate = formatBitrate(stats.bitrate_kbps);
      return info.audio
        ? t('With system sound · {fps} fps · {bitrate}', { fps, bitrate })
        : t('Without sound · {fps} fps · {bitrate}', { fps, bitrate });
    }
    return info.audio
      ? t('With system sound · {fps} fps', { fps: info.fps })
      : t('Without sound · {fps} fps', { fps: info.fps });
  };
  return (
    <Show when={sharingInfo()}>
      {(info) => (
        <div class="sharer-pill" role="status" aria-live="polite">
          <span class="dot live" aria-hidden="true" />
          <div class="col grow" style={{ 'min-width': 0 }}>
            <strong class="fs13 trunc">{t('You are sharing {label}', { label: info().label || t('your screen') })}</strong>
            <span class="t2 fs12">{status(info())}</span>
            <Show when={shareStats()}>{(stats) =>
              <details class="share-diagnostics fs12" aria-live="off">
                <summary>{t('Stream diagnostics')}</summary>
                <dl class="stream-metrics">
                  <Show when={stats().width && stats().height}><dt>{t('Video size')}</dt><dd>{stats().width} × {stats().height}</dd></Show>
                  <dt>{t('Capture rate')}</dt><dd>{formatNumber(stats().captured_fps, 1)} {unit('fps')}</dd>
                  <Show when={stats().encoded_fps !== undefined}><dt>{t('Encoding rate')}</dt><dd>{formatNumber(stats().encoded_fps!, 1)} {unit('fps')}</dd></Show>
                  <dt>{t('Encode time')}</dt><dd>{formatNumber(stats().encode_ms, 1)} {t('ms')}</dd>
                  <Show when={stats().attempted_frames !== undefined}>
                    <dt>{t('Fresh frames')}</dt><dd>{stats().fresh_frames}</dd>
                    <dt>{t('Replaced before encoding')}</dt><dd>{stats().replaced_frames ?? 0}</dd>
                    <dt>{t('Encode attempts')}</dt><dd>{stats().attempted_frames}</dd>
                    <dt>{t('Encoder skips')}</dt><dd>{stats().skipped_frames}</dd>
                  </Show>
                  <dt>{t('Queued for sending')}</dt><dd>{formatNumber(stats().sent_fps, 1)} {unit('fps')}</dd>
                  <Show when={stats().target_bitrate_kbps}><dt>{t('Target bitrate')}</dt><dd>{formatBitrate(stats().target_bitrate_kbps!)}</dd></Show>
                  <Show when={stats().dropped_frames !== undefined}><dt>{t('Dropped frames')}</dt><dd>{stats().dropped_frames}</dd></Show>
                </dl>
              </details>}
            </Show>
            <Show when={shareStats()?.picture === 'waiting' || shareStats()?.picture === 'black'}>
              <div class="auth-banner amber" role="note">
                <span class="fs12">{shareStats()?.picture === 'waiting'
                  ? t('Nothing has been captured yet. Open the shared window; a fullscreen game must fill the whole display.')
                  : t('The captured picture is black. For a fullscreen game, share it as Fullscreen game or share the display.')}</span>
              </div>
            </Show>
            <Show when={info().audio && screenAudioSource() === 'device'}>
              <div class="auth-banner amber" role="note">
                <span class="fs12">{t('This version of Windows cannot leave FinchSpeak out of the sound: people in the room will hear themselves with a delay. Update to Windows 10 2004 or newer.')}</span>
              </div>
            </Show>
          </div>
          <Icon name={info().audio ? 'vol' : 'vol-off'} size="sm" class="t2" title={info().audio ? t('System sound is shared') : t('System sound is not shared')} />
          <Button size="sm" variant="danger" icon="stop" loading={stoppingShare()} onClick={() => void stopSharing()}>{stoppingShare() ? t('Stopping…') : t('Stop sharing')}</Button>
        </div>
      )}
    </Show>
  );
}
