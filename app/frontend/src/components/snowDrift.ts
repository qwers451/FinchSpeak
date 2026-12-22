// Heights in CSS pixels, sampled approximately every 3 px along a button.
export function makeDrift(width: number) {
  const size = Math.min(96, Math.max(7, Math.round(width / 3)));
  return Array.from({ length: size }, (_, i) => {
    const x = i / (size - 1);
    return (6.8 + 1.6 * Math.sin(x * 8 + 0.5) + Math.sin(x * 16)) * Math.min(1, x * 7, (1 - x) * 7);
  });
}

// Push snow ahead of the brush. Whatever would spill over the rim becomes powder.
export function brush(snow: number[], fraction: number, direction: number) {
  const center = Math.round(Math.max(0, Math.min(1, fraction)) * (snow.length - 1));
  const radius = Math.min(4, Math.floor(snow.length / 3));
  let moved = 0;
  for (let i = Math.max(0, center - radius); i <= Math.min(snow.length - 1, center + radius); i++) {
    const scooped = snow[i] * (1 - Math.abs(i - center) / (radius + 1));
    snow[i] -= scooped;
    moved += scooped;
  }
  for (let j = 1; j <= 4 && moved > 0; j++) {
    const i = center + direction * (radius + j);
    if (i <= 0 || i >= snow.length - 1) break;
    const add = Math.min(moved, 14 - j - snow[i]);
    if (add <= 0) continue;
    snow[i] += add;
    moved -= add;
  }
  return moved;
}

export function refill(snow: number[], original: number[]) {
  let changed = false;
  for (let i = 0; i < snow.length; i++) {
    const difference = original[i] - snow[i];
    if (difference === 0) continue;
    snow[i] = Math.abs(difference) <= 0.8 ? original[i] : snow[i] + Math.sign(difference) * 0.8;
    changed = true;
  }
  return changed;
}

export function contour(snow: number[]) {
  const ridge = snow.map((height, i) => (100 * i / (snow.length - 1)).toFixed(2) + '% ' + (14 - height).toFixed(1) + 'px');
  return 'polygon(0 100%, ' + ridge.join(',') + ', 100% 100%)';
}
