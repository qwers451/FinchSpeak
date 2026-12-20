import { expect, it } from 'vitest';
import { makeDrift, brush, refill } from './snowDrift';

it('sweeps a furrow in either direction and piles snow ahead of the pointer', () => {
  for (const sign of [-1, 1]) {
    const snow = makeDrift(100);
    const before = snow.slice();
    const center = Math.floor(snow.length / 2);
    const powder = brush(snow, 0.5, sign);
    expect(snow[center]).toBeLessThan(before[center]);
    expect(snow.some((value, index) => (index - center) * sign > 0 && value > before[index])).toBe(true);
    const sum = (a: number[]) => a.reduce((x, y) => x + y, 0);
    expect(sum(snow) + powder).toBeCloseTo(sum(before));
    expect(snow.every(h => h >= 0 && h <= 13)).toBe(true);
    for (let i = 0; i < 25; i++) refill(snow, before);
    expect(snow).toEqual(before);
  }
});

it('sheds snow over the edge without retaining an unbounded trail', () => {
  const snow = makeDrift(18);
  expect(brush(snow, 1, 1)).toBeGreaterThan(0);
  for (let i = 0; i < 100; i++) brush(snow, i % 2, i % 2 === 0 ? -1 : 1);
  expect(snow.every(h => h >= 0 && h <= 13)).toBe(true);
  expect(makeDrift(5000).length).toBeLessThanOrEqual(96);
});
