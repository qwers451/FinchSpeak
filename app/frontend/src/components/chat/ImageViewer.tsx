import { createMemo, createResource, createSignal, onCleanup, onMount, Show } from 'solid-js';
import { Portal } from 'solid-js/web';
import { imageUrl } from '../../stores/attachmentStore';
import type { AttachmentInfo } from '../../types';
import { Button, Modal, pushToast } from '../../ui';
import { t } from '../../i18n';
import './gallery.css';

// Clipboard implementations accept PNG. Decode the full original at natural resolution,
// independently of the visible crop, zoom level and device pixel ratio.
async function copyImage(image: HTMLImageElement) {
  try {
    const canvas = document.createElement('canvas');
    canvas.width = image.naturalWidth;
    canvas.height = image.naturalHeight;
    canvas.getContext('2d')!.drawImage(image, 0, 0);
    const png = new Promise<Blob>((resolve, reject) =>
      canvas.toBlob(blob => blob ? resolve(blob) : reject(), 'image/png'));
    await navigator.clipboard.write([new ClipboardItem({ 'image/png': png })]);
    pushToast({ kind: 'success', title: t('Image copied') });
  } catch {
    pushToast({ kind: 'error', title: t('Could not copy image') });
  }
}

function Picture(props: { attachment: AttachmentInfo; ready: (image?: HTMLImageElement) => void }) {
  const [url] = createResource(() => imageUrl(props.attachment).catch(() => null));
  const [failed, setFailed] = createSignal(false);
  const [size, setSize] = createSignal({ width: 0, height: 0 });
  const [bounds, setBounds] = createSignal({ width: 0, height: 0 });
  const [zoom, setZoom] = createSignal<number>();
  const [offset, setOffset] = createSignal({ x: 0, y: 0 });
  let stage!: HTMLDivElement;
  let drag: { id: number; x: number; y: number } | undefined;
  const fit = () => Math.min(1, bounds().width / size().width, bounds().height / size().height) || 1;
  const scale = () => zoom() ?? fit();
  const measure = () => setBounds({ width: stage.clientWidth, height: stage.clientHeight });
  onMount(() => {
    measure();
    const observer = new ResizeObserver(measure);
    observer.observe(stage);
    onCleanup(() => observer.disconnect());
  });
  const clamp = (amount: number, overflow: number) => {
    const limit = Math.max(0, overflow / 2);
    return Math.max(-limit, Math.min(limit, amount));
  };
  const position = createMemo(() => ({
    x: clamp(offset().x, size().width * scale() - bounds().width),
    y: clamp(offset().y, size().height * scale() - bounds().height),
  }));
  function actualSize() {
    setOffset({ x: 0, y: 0 });
    setZoom(1);
  }
  function adjust(next?: number, x = 0, y = 0) {
    const factor = next === undefined ? undefined : Math.min(8, Math.max(fit(), next));
    const ratio = (factor ?? fit()) / scale();
    const previous = position();
    setOffset(factor === undefined ? { x: 0, y: 0 } : {
      x: x + (previous.x - x) * ratio, y: y + (previous.y - y) * ratio,
    });
    setZoom(factor === fit() ? undefined : factor);
  }
  return <>
    <div ref={stage} class="img-viewer gallery-stage"
      on:wheel={event => {
        event.preventDefault();
        const rect = stage.getBoundingClientRect();
        adjust(scale() * (event.deltaY < 0 ? 1.25 : 0.8),
          event.clientX - rect.left - rect.width / 2, event.clientY - rect.top - rect.height / 2);
      }}
      onDblClick={() => scale() === 1 ? adjust() : actualSize()}
      onPointerDown={event => {
        if (event.button !== 0 || scale() <= fit()) return;
        stage.setPointerCapture(event.pointerId);
        drag = { id: event.pointerId, x: event.clientX - position().x, y: event.clientY - position().y };
      }}
      onPointerMove={event => {
        if (drag?.id === event.pointerId) setOffset({ x: event.clientX - drag.x, y: event.clientY - drag.y });
      }}
      onLostPointerCapture={() => { drag = undefined; }}>
      <Show when={!failed() && url()} fallback={url.loading ? <span class="spin" /> : <span class="tr">{t('The picture could not be loaded.')}</span>}>
        <img src={url() ?? undefined} alt={props.attachment.filename} draggable={false}
          style={{ width: size().width * scale() + 'px', height: size().height * scale() + 'px',
            transform: `translate(${position().x}px, ${position().y}px)`, cursor: scale() > fit() ? 'grab' : 'zoom-in' }}
          onLoad={event => {
            const image = event.currentTarget;
            measure();
            setSize({ width: image.naturalWidth, height: image.naturalHeight });
            props.ready(image);
          }}
          onError={() => setFailed(true)} />
      </Show>
    </div>
    <div class="row g4 gallery-zoom">
      <Button size="sm" variant="ghost" label={t('Zoom out')} disabled={scale() <= fit()} onClick={() => adjust(scale() / 1.25)}>−</Button>
      <Button size="sm" variant="ghost" label={t('Actual size')} title={t('Actual size')} onClick={actualSize}>{Math.round(scale() * 100)}%</Button>
      <Button size="sm" variant="ghost" label={t('Zoom in')} disabled={scale() >= 8} onClick={() => adjust(scale() * 1.25)}>+</Button>
      <Button size="sm" variant="ghost" onClick={() => adjust()}>{t('Fit')}</Button>
    </div>
  </>;
}

export function ImageViewer(props: {
  attachment: AttachmentInfo; images: AttachmentInfo[]; onClose: () => void;
  download: (attachment: AttachmentInfo) => import('solid-js').JSX.Element;
}) {
  const [selected, setSelected] = createSignal(props.attachment);
  const [image, setImage] = createSignal<HTMLImageElement>();
  const index = () => props.images.findIndex(item => item.id === selected().id);
  function step(direction: number) {
    const next = props.images[index() + direction];
    if (next) {
      setImage(undefined);
      setSelected(next);
    }
  }
  const keydown = (event: KeyboardEvent) => {
    if (event.key === 'Escape') {
      event.stopPropagation();
      props.onClose();
      return;
    }
    if (event.key !== 'ArrowLeft' && event.key !== 'ArrowRight') return;
    event.preventDefault();
    event.stopPropagation();
    step(event.key === 'ArrowLeft' ? -1 : 1);
  };
  window.addEventListener('keydown', keydown, true);
  onCleanup(() => window.removeEventListener('keydown', keydown, true));
  return <Portal>
    <Modal open onClose={props.onClose} title={selected().filename} width="min(96vw, 1600px)">
      <div class="gallery-viewer">
        <Show when={selected()} keyed>{item => <Picture attachment={item} ready={setImage} />}</Show>
        <div class="row g4 gallery-controls">
          <Show when={props.images.length > 1}>
            <Button size="sm" variant="ghost" label={t('Previous image')} disabled={index() <= 0} onClick={() => step(-1)}>←</Button>
            <span class="fs12 t2">{index() + 1} / {props.images.length}</span>
            <Button size="sm" variant="ghost" label={t('Next image')} disabled={index() >= props.images.length - 1} onClick={() => step(1)}>→</Button>
          </Show>
          <Button size="sm" variant="ghost" iconOnly icon="copy" label={t('Copy image')} disabled={!image()} onClick={() => void copyImage(image()!)} />
          {props.download(selected())}
        </div>
      </div>
    </Modal>
  </Portal>;
}
