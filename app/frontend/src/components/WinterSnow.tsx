import { onCleanup, onMount } from 'solid-js';
import { brush, contour, makeDrift, refill } from './snowDrift';

const targets = ':is(.sidebar,.upanel,.mhead,.tree-bar,.vstrip,.composer,.voice-controls) .btn, .btn.winter-entry, .btn.primary';
type Drift = { snow: number[]; original: number[]; touched: number };

export function WinterSnow() {
  let layer!: HTMLDivElement;

  onMount(() => {
    const shell = layer.parentElement!;
    const reduced = window.matchMedia?.('(prefers-reduced-motion: reduce)');
    const patches = new Map<HTMLElement, Drift>();
    const flakes = Array.from(layer.querySelectorAll('i'));
    const drifting = new WeakSet<HTMLElement>();
    let restore: ReturnType<typeof setInterval> | undefined;
    let frame = 0;
    let previousX = 0;
    let previousY = 0;
    let lastMove = -Infinity;
    let x = 0;
    let y = 0;

    const reset = () => {
      shell.classList.remove('snow-play');
      document.removeEventListener('pointermove', move);
      cancelAnimationFrame(frame);
      frame = 0;
      clearInterval(restore);
      restore = undefined;
      for (const button of patches.keys()) button.style.removeProperty('--snow-ridge');
      patches.clear();
      layer.querySelectorAll('b').forEach(particle => particle.remove());
    };
    const settle = () => {
      for (const [button, patch] of patches) {
        if (button.isConnected && performance.now() - patch.touched < 2400) continue;
        if (!button.isConnected || !refill(patch.snow, patch.original)) {
          button.style.removeProperty('--snow-ridge');
          patches.delete(button);
        } else button.style.setProperty('--snow-ridge', contour(patch.snow));
      }
      if (!patches.size) {
        clearInterval(restore);
        restore = undefined;
      }
    };

    function scatter(direction: number, amount: number) {
      // A bounded, short-lived spray. All particles ignore input.
      const count = Math.min(6, Math.ceil(amount / 3), 32 - layer.childElementCount + flakes.length);
      for (let i = 0; i < count; i++) {
        const dot = document.createElement('b');
        const dx = direction * (5 + Math.random() * 25);
        const lift = 4 + Math.random() * 13;
        dot.style.left = x + 'px';
        dot.style.top = y + 'px';
        layer.append(dot);
        const animation = dot.animate([
          { transform: 'translate(0,0)', opacity: 1 },
          { transform: 'translate(' + dx * .5 + 'px,-' + lift + 'px)', opacity: .9, offset: .33 },
          { transform: 'translate(' + dx + 'px,24px)', opacity: 0 },
        ], { duration: 310 + Math.random() * 130, easing: 'ease-out' });
        animation.onfinish = animation.oncancel = () => dot.remove();
      }
    }

    function sweep(time: number) {
      frame = 0;
      const continuous = time - lastMove < 140;
      const dx = continuous ? x - previousX : 0;
      const dy = continuous ? y - previousY : 0;
      previousX = x;
      previousY = y;
      lastMove = time;
      const at = (offset: number) => document.elementFromPoint(x, y + offset)?.closest<HTMLElement>(targets);
      const button = at(0) ?? at(10);
      const bounds = button?.getBoundingClientRect();
      // Batch geometry reads before any writes. No animation loop while idle.
      const nearby: [HTMLElement, number][] = [];
      for (const flake of flakes) {
        const rect = flake.getBoundingClientRect();
        const distance = Math.hypot(rect.left - x, rect.top - y);
        if (distance < 52) nearby.push([flake, rect.left < x ? -1 : 1]);
      }
      for (const [flake, side] of nearby) {
        if (drifting.has(flake)) continue;
        drifting.add(flake);
        const push = flake.animate([
          { translate: '0 0' },
          { translate: (side * 29 + dx * .25) + 'px ' + Math.min(15, dy * .25 - 9) + 'px', offset: .32 },
          { translate: '0 0' },
        ], { duration: 560, easing: 'ease-out' });
        push.onfinish = push.oncancel = () => drifting.delete(flake);
      }
      if (!button || !bounds || y < bounds.top - 11 || y > bounds.top + 8 || bounds.width < 18) return;
      const inset = Math.min(11, bounds.width * .16);
      const width = bounds.width - 2 * inset;
      const fraction = (x - bounds.left - inset) / width;
      if (fraction < 0 || fraction > 1) return;
      const direction = dx ? Math.sign(dx) : fraction < .5 ? -1 : 1;
      let patch = patches.get(button);
      if (!patch) {
        const original = makeDrift(width);
        patch = { original, snow: original.slice(), touched: time };
        patches.set(button, patch);
      }
      patch.touched = time;
      // Interpolate fast sweeps so a quick flick still carves a continuous track.
      const steps = Math.min(12, Math.max(1, Math.ceil(Math.abs(dx) / 6)));
      let powder = 0;
      for (let i = steps - 1; i >= 0; i--) {
        powder += brush(patch.snow, fraction - dx * i / (steps * width), direction);
      }
      button.style.setProperty('--snow-ridge', contour(patch.snow));
      if (powder > 0) scatter(direction, powder);
      restore ??= setInterval(settle, 220);
    }

    function move(event: PointerEvent) {
      if (event.pointerType === 'touch') return;
      x = event.clientX;
      y = event.clientY;
      if (!frame) frame = requestAnimationFrame(sweep);
    }
    const sync = () => {
      if (document.hidden || reduced?.matches) return reset();
      shell.classList.add('snow-play');
      document.addEventListener('pointermove', move, { passive: true });
    };
    sync();
    reduced?.addEventListener('change', sync);
    document.addEventListener('visibilitychange', sync);
    onCleanup(() => {
      reduced?.removeEventListener('change', sync);
      document.removeEventListener('visibilitychange', sync);
      reset();
    });
  });

  return <div ref={layer} class="winter-snow" aria-hidden="true">
    {Array.from({ length: 22 }, (_, i) => <i style={{ left: (i * 37 % 100) + '%', 'animation-delay': -(i * 7 % 17) + 's', 'animation-duration': (12 + i % 8) + 's' }} />)}
  </div>;
}
