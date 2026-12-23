import { Channel, invoke } from '@tauri-apps/api/core';
import { createEffect, createMemo, createSignal, onCleanup, onMount, Show } from 'solid-js';
import { closeEndedShare, endedShare, stopWatching } from '../../stores/screenStore';
import { connectionStatus, knownUsers } from '../../stores/sessionStore';
import { allVoiceParticipants, pingRtt } from '../../stores/voiceStore';
import { receiverReady, viewerStats, viewerTarget as watching } from '../../stores/screenState';
import './stream.css';
import { screenAudioKey, setVolume, volumeFor } from '../../stores/volumeStore';
import { Button, Icon, Slider, pushToast } from '../../ui';
import { ENDED_AUTOCLOSE_MS, ViewerMachine, type ViewerSnapshot } from './viewerState';
import { formatBitrate, formatNumber, t, unit } from '../../i18n';
import { h264Codec, parseVideoChunk } from './videoChunk';

// Constrained Baseline, level 5.1, until the first key frame names the real profile and level.
// A low level here makes some decoders refuse 1080p and above.
const CODEC = 'avc1.42C033';
/** The HUD fades out after this long without the mouse moving. */
const HUD_HIDE_MS = 3000;
/** A queue this long is a burst when it empties quickly, and a decoder that falls behind when it stays. */
const LONG_DECODE_QUEUE = 8;
const LONG_QUEUE_MS = 250;
/** More than the longest chain the native side releases at once. */
const MAX_DECODE_QUEUE = 72;

const INITIAL: ViewerSnapshot = { status: 'connecting', endReason: null, fps: 0, bitrateKbps: 0, width: 0, height: 0, wantKeyFrame: false };

/** E3/E4: the picture of the share you watch, with HUD, volume, full screen and every state of the stream. */
export function ViewerPanel() {
  const share = () => watching();
  return <Show keyed when={share()}>{(current) => <Viewer peerId={current.peer_id} userId={current.user_id} />}</Show>;
}

function Viewer(props: { peerId: number; userId: string }) {
  const target = watching()!;
  // The share this panel subscribed to; it unsubscribes only while that is still what we watch.
  const ownUserId = props.userId;
  const ownPeerId = props.peerId;
  let canvas: HTMLCanvasElement | undefined;
  let frame: HTMLDivElement | undefined;
  let decoder: VideoDecoder | null = null;
  // A network burst can contain several distinct display intervals.
  const pending: VideoFrame[] = [];
  let arrivalsSinceDraw = 0;
  let refresh: number | undefined;
  let closed = false;
  let waitingForKey = true;
  let lastTimestamp = 0;
  let codec = CODEC;
  let queueLongSince: number | undefined;
  const machine = new ViewerMachine(performance.now());
  const [view, setView] = createSignal<ViewerSnapshot>(INITIAL);
  const [hud, setHud] = createSignal(true);
  const [fullscreen, setFullscreen] = createSignal(false);
  const [floating, setFloating] = createSignal(false);
  const [nativePip, setNativePip] = createSignal(false);
  const [details, setDetails] = createSignal(false);
  let pipVideo: HTMLVideoElement | undefined;
  const pipActive = () => floating() || nativePip();
  let hudTimer: ReturnType<typeof setTimeout> | undefined;

  const name = createMemo(() => {
    const person = allVoiceParticipants().find((participant) => participant.peer_id === props.peerId);
    return knownUsers().find((user) => user.id === props.userId)?.display_name || person?.username || t('Someone');
  });
  const volumeKey = () => `screen:${props.userId}`;

  const askForKeyFrame = () => { invoke('request_idr_keyframe', { targetPeerId: props.peerId }).catch(console.error); };

  // Minimized or fully covered: nothing is drawn, so decoding deltas is wasted work and a suspended page would pile them up.
  const pageHidden = () => !nativePip() && document.hidden;

  const discardPending = () => {
    if (refresh !== undefined) cancelAnimationFrame(refresh);
    refresh = undefined;
    for (const picture of pending.splice(0)) picture.close();
    arrivalsSinceDraw = 0;
  };

  /** Throw the decoder away and start clean: the next picture must be a key frame, which we ask for now. */
  const resyncDecoder = (ask = true) => {
    if (closed) return;
    if (decoder && decoder.state !== 'closed') { try { decoder.close(); } catch { /* already closed */ } }
    waitingForKey = true;
    createDecoder();
    if (ask) askForKeyFrame();
  };

  const createDecoder = () => {
    discardPending();
    const ctx = canvas?.getContext('2d');
    if (!ctx) return;
    const draw = () => {
      refresh = undefined;
      const picture = pending.shift();
      arrivalsSinceDraw = 0;
      if (!picture) return;
      try {
        if (canvas && !closed && !pageHidden()) {
          if (canvas.width !== picture.displayWidth || canvas.height !== picture.displayHeight) {
            canvas.width = picture.displayWidth;
            canvas.height = picture.displayHeight;
          }
          ctx.drawImage(picture, 0, 0, picture.displayWidth, picture.displayHeight);
          machine.frame(picture.displayWidth, picture.displayHeight, performance.now());
        }
      } finally {
        picture.close();
        if (pending.length && !closed) refresh = requestAnimationFrame(draw);
      }
    };
    decoder = new VideoDecoder({
      output: (picture: VideoFrame) => {
        if (closed || pageHidden()) { picture.close(); return; }
        // Preserve the short tail of a network burst. Drop only stale pictures
        // unless playback fell more than eight frames behind in one refresh.
        arrivalsSinceDraw++;
        while (pending.length) {
          const first = pending[0];
          if (!nativePip() && arrivalsSinceDraw <= 8 && pending.length < 3
            && picture.timestamp - first.timestamp <= 40_000
            && picture.displayWidth === first.displayWidth && picture.displayHeight === first.displayHeight) break;
          pending.shift()?.close();
        }
        pending.push(picture);
        // A hidden window may suspend animation frames while its PiP is still visible.
        if (nativePip()) {
          if (refresh !== undefined) cancelAnimationFrame(refresh);
          draw();
        } else if (refresh === undefined) refresh = requestAnimationFrame(draw);
      },
      error: (e: unknown) => {
        // A broken stream closes the decoder for good: start over and ask for a key frame.
        console.error('WebCodecs VideoDecoder error:', e);
        if (closed) return;
        waitingForKey = true;
        machine.decoderReset(performance.now());
        createDecoder();
        askForKeyFrame();
      },
    });
    decoder.configure({ codec, optimizeForLatency: true });
  };

  /** Whether the decoder has been behind for longer than a burst takes. */
  const decoderBehind = () => {
    const queued = decoder?.decodeQueueSize ?? 0;
    if (queued < LONG_DECODE_QUEUE) { queueLongSince = undefined; return false; }
    queueLongSince ??= performance.now();
    return queued >= MAX_DECODE_QUEUE || performance.now() - queueLongSince >= LONG_QUEUE_MS;
  };

  /** Tell the decoder about another profile. A key frame starts over anyway, so nothing is lost. */
  const followProfile = (data: Uint8Array) => {
    const actual = h264Codec(data);
    if (!actual || actual === codec || !decoder || decoder.state !== 'configured') return;
    codec = actual;
    try {
      decoder.configure({ codec, optimizeForLatency: true });
    } catch (err) {
      console.error('Failed to configure VideoDecoder:', codec, err);
      codec = CODEC;
    }
  };

  const showHud = () => {
    setHud(true);
    clearTimeout(hudTimer);
    hudTimer = setTimeout(() => setHud(false), HUD_HIDE_MS);
  };

  let suspended = pageHidden();
  const onVisibility = () => {
    const hidden = pageHidden();
    if (suspended === hidden || closed) return;
    suspended = hidden;
    if (hidden) { discardPending(); waitingForKey = true; return; }
    if (decoder) resyncDecoder();
  };
  // Native PiP keeps playing even when the main window is minimized.
  createEffect(onVisibility);

  onMount(async () => {
    showHud();
    const tick = setInterval(() => {
      const now = performance.now();
      const snapshot = machine.tick(now);
      setView(snapshot);
      // A timer cannot invalidate a decoder reference. The transport already
      // withholds dependent deltas when a frame really went missing.
      if (!pageHidden() && snapshot.wantKeyFrame) askForKeyFrame();
    }, 500);
    onCleanup(() => clearInterval(tick));

    const onFullscreen = () => setFullscreen(document.fullscreenElement === frame);
    const onKey = (event: KeyboardEvent) => {
      if (event.key !== 'Escape') return;
      if (details()) setDetails(false);
      else if (!document.fullscreenElement) {
        setFullscreen(false);
        setFloating(false);
      }
    };
    document.addEventListener('keydown', onKey);
    onCleanup(() => document.removeEventListener('keydown', onKey));
    document.addEventListener('fullscreenchange', onFullscreen);
    onCleanup(() => document.removeEventListener('fullscreenchange', onFullscreen));

    document.addEventListener('visibilitychange', onVisibility);
    onCleanup(() => document.removeEventListener('visibilitychange', onVisibility));

    if (typeof (window as unknown as { VideoDecoder?: unknown }).VideoDecoder === 'undefined') {
      receiverReady(target, null);
      machine.unsupported();
      setView(machine.tick(performance.now()));
      return;
    }
    try {
      const support = await VideoDecoder.isConfigSupported({ codec: CODEC, optimizeForLatency: true });
      if (closed) return;
      if (!support.supported) throw new Error('H.264 is not supported');
      createDecoder();
      const onFrameChannel = new Channel<ArrayBuffer>();
      onFrameChannel.onmessage = (message: ArrayBuffer) => {
        const chunk = parseVideoChunk(message);
        if (!chunk) return;
        if (chunk.ticket !== undefined) void invoke('ack_video_frame', { ticket: chunk.ticket }).catch(console.error);
        if (closed) return;
        machine.chunk(chunk.data.byteLength);
        if (!decoder || decoder.state !== 'configured') return;
        if (pageHidden()) { waitingForKey = true; return; }
        if (decoderBehind()) {
          queueLongSince = undefined;
          resyncDecoder(!chunk.isKey);
          if (!chunk.isKey || !decoder || decoder.state !== 'configured') return;
        }
        if (waitingForKey && !chunk.isKey) return;
        if (chunk.isKey) followProfile(chunk.data);
        // Real time in microseconds; it must strictly increase for the decoder.
        const now = chunk.timestamp !== undefined ? chunk.timestamp * 1000 : Math.round(performance.now() * 1000);
        const timestamp = now > lastTimestamp ? now : lastTimestamp + 1;
        try {
          decoder.decode(new EncodedVideoChunk({ type: chunk.isKey ? 'key' : 'delta', timestamp, data: chunk.data }));
          waitingForKey = false;
          lastTimestamp = timestamp;
        } catch (err) {
          console.error('Failed to decode video chunk:', err);
          waitingForKey = true;
          machine.decoderReset(performance.now());
          askForKeyFrame();
        }
      };
      receiverReady(target, onFrameChannel);
    } catch (err) {
      if (closed) return;
      receiverReady(target, null);
      console.error('Failed to initialize VideoDecoder:', err);
      machine.unsupported();
      setView(machine.tick(performance.now()));
    }
  });

  // Our own connection dropping and coming back is part of the picture's story.
  const offline = () => connectionStatus() !== 'connected';
  let wasOffline = false;
  createEffect(() => {
    const now = offline();
    if (now !== wasOffline) {
      wasOffline = now;
      machine.connection(now, performance.now());
    }
  });

  const releasePip = () => {
    const video = pipVideo;
    if (!video) return;
    pipVideo = undefined;
    setNativePip(false);
    if (document.pictureInPictureElement === video) void document.exitPictureInPicture().catch(console.error);
    (video.srcObject as MediaStream | null)?.getTracks().forEach((track) => track.stop());
    video.srcObject = null;
  };

  onCleanup(() => {
    closed = true;
    discardPending();
    releasePip();
    clearTimeout(hudTimer);
    if (decoder && decoder.state !== 'closed') decoder.close();
    if (document.fullscreenElement === frame) void document.exitFullscreen().catch(console.error);
    // Closing the panel must not leave the sharer's sound and picture subscribed.
    const current = watching();
    if (current && current.user_id === ownUserId && current.peer_id === ownPeerId) void stopWatching();
  });

  const toggleFullscreen = async () => {
    releasePip();
    setFloating(false);
    try {
      if (document.fullscreenElement === frame) await document.exitFullscreen();
      else if (fullscreen()) setFullscreen(false);
      else if (frame?.requestFullscreen && document.fullscreenEnabled) await frame.requestFullscreen();
      else setFullscreen(true);
    } catch (err) {
      if (!document.fullscreenElement) setFullscreen(true);
      else pushToast({ kind: 'warn', title: t('Full screen is not available'), text: String(err) });
    }
  };

  const pictureInPicture = async () => {
    if (!canvas) return;
    if (pipVideo) { releasePip(); return; }
    if (floating()) { setFloating(false); return; }
    if (fullscreen()) await toggleFullscreen();
    if (closed) return;
    const video = document.createElement('video');
    if (!document.pictureInPictureEnabled || !video.requestPictureInPicture || !canvas.captureStream) {
      setFloating(true);
      return;
    }
    pipVideo = video;
    try {
      video.muted = true;
      video.srcObject = canvas.captureStream();
      await video.play();
      if (video !== pipVideo) return;
      video.addEventListener('leavepictureinpicture', () => {
        if (video === pipVideo) releasePip();
      }, { once: true });
      await video.requestPictureInPicture();
      if (video === pipVideo) setNativePip(true);
      else if (document.pictureInPictureElement === video) await document.exitPictureInPicture();
    } catch {
      if (video !== pipVideo) return;
      releasePip();
      setFloating(true);
    }
  };

  const copyDetails = () => {
    void navigator.clipboard?.writeText(`FinchSpeak viewer\ncodec: ${codec}\nVideoDecoder: ${typeof (window as unknown as { VideoDecoder?: unknown }).VideoDecoder}\nagent: ${navigator.userAgent}`);
    pushToast({ kind: 'success', title: t('Details copied') });
  };

  const status = () => view().status;
  const grade = () => {
    if (status() !== 'live') return status() === 'buffering' || status() === 'decoder-reset' ? 'interrupted' : 'waiting';
    const stats = viewerStats();
    return stats?.dropped_frames || stats?.keyframe_requests ? 'interrupted' : 'stable';
  };
  const gradeLabel = () => ({ waiting: t('No picture'), stable: t('Stable video'), interrupted: t('Video interruptions') })[grade()];
  const showOverlay = () => ['connecting', 'buffering', 'decoder-reset', 'reconnecting', 'unsupported'].includes(status());
  const overlay = () => ({
    connecting: { head: 'Waiting for the first picture…', body: t("Asking {name}'s computer for a full frame. Usually under a second.", { name: name() }), spin: true },
    buffering: { head: 'Catching up…', body: 'Waiting for the video to resume.', spin: true },
    'decoder-reset': { head: 'Restoring the picture…', body: 'A frame could not be decoded; asking for a fresh one.', spin: true },
    reconnecting: { head: 'Reconnecting…', body: 'The picture resumes automatically when you are back.', spin: true },
    unsupported: { head: 'This computer cannot play the video', body: 'Its graphics driver has no H.264 decoder. Voice still works. Update the graphics driver, or ask for a window share at lower quality.', spin: false },
  } as Record<string, { head: string; body: string; spin: boolean }>)[status()];

  return (
    <div ref={frame} class="viewer" classList={{ 'is-fullscreen': fullscreen(), 'is-floating': floating() }} onMouseMove={showHud} onPointerDown={showHud} role="region" aria-label={t("{name}'s shared screen", { name: name() })}>
      <canvas ref={canvas} class="viewer-canvas" onDblClick={() => void toggleFullscreen()} />

      <Show when={showOverlay() && overlay()}>
        {(o) => (
          <div class={`viewer-overlay${status() === 'unsupported' ? ' bad' : ''}`} role="status">
            <Show when={o().spin}><span class="spin" /></Show>
            <strong class="head viewer-title">{t(o().head)}</strong>
            <span class="t2 fs12 viewer-description">{t(o().body)}</span>
            <Show when={status() === 'unsupported'}><Button size="sm" variant="secondary" icon="copy" onClick={copyDetails}>{t('Copy details')}</Button></Show>
          </div>
        )}
      </Show>

      <div class={`viewer-hud top${hud() || showOverlay() || details() ? ' on' : ''}`}>
        <span class="tag cyan">{name()}</span>
        <Show when={view().width > 0}><span class="tag cyan">{view().width} × {view().height}</span></Show>
        <Show when={status() === 'live'}><span class="tag cyan">{view().fps} {unit('fps')} · {formatBitrate(view().bitrateKbps)}</span></Show>
        <Button size="sm" variant="ghost" class="stream-grade" icon="bars" label={t('Stream diagnostics')}
          data-grade={grade()} title={t('Stream diagnostics')} aria-expanded={details()} onClick={() => setDetails(!details())}>
          {gradeLabel()}
        </Button>
      </div>

      <Show when={details()}>
        <dl class="stream-metrics fs12" aria-label={t('Stream diagnostics')}>
          <dt>{t('Display rate')}</dt><dd>{view().fps} {unit('fps')}</dd>
          <dt>{t('Video bitrate')}</dt><dd>{formatBitrate(viewerStats()?.bitrate_kbps ?? view().bitrateKbps)}</dd>
          <Show when={viewerStats()}>{(stats) => <>
            <dt>{t('Receive rate')}</dt><dd>{formatNumber(stats().received_fps, 1)} {unit('fps')}</dd>
            <dt>{t('Dropped frames')}</dt><dd>{stats().dropped_frames}</dd>
            <dt>{t('Keyframe requests')}</dt><dd>{stats().keyframe_requests}</dd>
          </>}</Show>
          <Show when={pingRtt() !== null}><dt>{t('Server RTT')}</dt><dd>{pingRtt()} {t('ms')}</dd></Show>
        </dl>
      </Show>

      <div class={`viewer-hud bottom${hud() ? ' on' : ''}`}>
        <Icon name={volumeFor(volumeKey()) === 0 ? 'vol-off' : 'vol'} size="sm" />
        <div class="viewer-volume">
          <Slider cool label={t('Volume of the shared sound')} min={0} max={2} step={0.05} value={volumeFor(volumeKey())} onChange={(value) => void setVolume(volumeKey(), screenAudioKey(props.peerId), value)} />
        </div>
        <span class="grow" />
        <Button iconOnly size="sm" variant="ghost" icon="pip" aria-pressed={pipActive()} label={pipActive() ? t('Exit picture in picture') : t('Picture in picture')} onClick={() => void pictureInPicture()} />
        <Button iconOnly size="sm" variant="ghost" icon="full" label={fullscreen() ? t('Leave full screen') : t('Full screen')} onClick={() => void toggleFullscreen()} />
        <Button size="sm" variant="secondary" icon="x" onClick={() => void stopWatching()}>{t('Stop watching')}</Button>
      </div>
    </div>
  );
}

/** E4: the share you watched has ended; says why, and closes by itself after ten seconds. */
export function EndedPanel() {
  const reason = () => endedShare();
  return <Show when={reason()}>{(ended) => <Ended name={ended().name} reason={ended().reason} />}</Show>;
}

function Ended(props: { name: string; reason: 'stopped' | 'left' | 'disconnected' | 'room-closed' }) {
  const text = () => ({
    stopped: { head: t('{name} stopped sharing', { name: props.name }), body: t('The room is still going. You can keep talking.') },
    left: { head: t('{name} left the room', { name: props.name }), body: t('Their screen share ended with the call.') },
    disconnected: { head: t('{name} lost the connection', { name: props.name }), body: t('Their screen share ended. It starts again if they come back and share.') },
    'room-closed': { head: t('The voice room was closed'), body: t('An admin deleted this room, so the screen share ended.') },
  })[props.reason];
  const timer = setTimeout(closeEndedShare, ENDED_AUTOCLOSE_MS);
  onCleanup(() => clearTimeout(timer));
  return (
    <div class="viewer ended" role="status">
      <div class="viewer-overlay ended-overlay">
        <strong class="head viewer-title">{text().head}</strong>
        <span class="t2 fs12">{text().body}</span>
        <Button variant="primary" size="sm" onClick={closeEndedShare}>{t('Back to the room')}</Button>
      </div>
    </div>
  );
}
