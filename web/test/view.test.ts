import { describe, expect, it } from 'vitest';
import { BlockIndex, PixelThinner, fmtTime, laneLayout, pan, segmentDistance, tToX, ticks, xToT, zoomAt } from '../src/model/view';

const bounds = { t0: 0, t1: 1_000_000 };

describe('time and pixels', () => {
  const v = { t0: 1000, t1: 3000 };
  it('maps both ways', () => {
    expect(tToX(v, 200, 2000)).toBe(100);
    expect(xToT(v, 200, 100)).toBe(2000);
  });
  it('zoom keeps the anchor under the cursor', () => {
    const z = zoomAt({ t0: 100_000, t1: 500_000 }, 0.5, 200_000, bounds);
    expect(z.t1 - z.t0).toBe(200_000);
    expect(tToX(z, 100, 200_000)).toBeCloseTo(25);
  });
  it('never zooms or pans outside the run, nor below the minimum span', () => {
    expect(zoomAt({ t0: 0, t1: 900_000 }, 10, 5, bounds)).toEqual(bounds);
    const tiny = zoomAt({ t0: 0, t1: 1000 }, 0.0001, 500, bounds);
    expect(tiny.t1 - tiny.t0).toBeGreaterThanOrEqual(200);
    expect(pan({ t0: 100, t1: 300 }, -500, bounds)).toEqual({ t0: 0, t1: 200 });
    expect(pan({ t0: 999_000, t1: 999_500 }, 9e9, bounds)).toEqual({ t0: 999_500, t1: 1_000_000 });
  });
});

describe('ticks', () => {
  it('are round, inside the window and no denser than asked', () => {
    for (const span of [300, 7_777, 123_456, 9_999_999]) {
      const ts = ticks({ t0: 1234, t1: 1234 + span }, 8);
      expect(ts.major.length).toBeGreaterThan(1);
      expect(ts.major.length).toBeLessThanOrEqual(9);
      for (const t of ts.major) { expect(t % ts.step).toBe(0); expect(t).toBeGreaterThanOrEqual(1234); expect(t).toBeLessThanOrEqual(1234 + span); }
    }
  });
  it('formats with only the digits the step needs', () => {
    expect(fmtTime(812_345)).toBe('812.345 ms');
    expect(fmtTime(812_000, 1000)).toBe('812 ms');
    expect(fmtTime(812_500, 500)).toBe('812.5 ms');
    expect(fmtTime(2_500_000, 500_000)).toBe('2.5 s');
    expect(fmtTime(0, 1000)).toBe('0');
  });
});

describe('BlockIndex culling', () => {
  it('returns exactly the overlapping intervals, including rare long ones', () => {
    const n = 5000;
    const s = new Float64Array(n), e = new Float64Array(n);
    for (let i = 0; i < n; i++) { s[i] = i * 10; e[i] = s[i]! + (i % 997 === 0 ? 20_000 : 15); }
    const ix = new BlockIndex(s, e);
    for (const [a, b] of [[0, 5], [12_345, 12_400], [49_000, 90_000], [-10, -1]] as const) {
      const got: number[] = [];
      ix.query(a, b, (i) => got.push(i));
      const want = [...s.keys()].filter((i) => s[i]! <= b && e[i]! >= a);
      expect(got).toEqual(want);
    }
  });
  it('touches only a small part of a large trace', () => {
    const n = 50_000;
    const s = Float64Array.from({ length: n }, (_, i) => i), e = s.map((x) => x + 5);
    const ix = new BlockIndex(s, e);
    ix.query(25_000, 25_100, () => {});
    expect(ix.lastScanned).toBeLessThan(1000);
  });
});

describe('level of detail', () => {
  it('keeps one mark per lane pair and pixel column', () => {
    const th = new PixelThinner(1000);
    expect(th.take(3, 10.2, 11)).toBe(true);
    expect(th.take(3, 10.3, 11.2)).toBe(false);
    expect(th.take(4, 10.3, 11.2)).toBe(true);
    expect(th.take(3, 10.3, 14)).toBe(true);
    th.reset();
    expect(th.take(3, 10.2, 11)).toBe(true);
  });
  it('merges wider columns when the sheet is crowded', () => {
    const th = new PixelThinner(1000, 5);
    expect(th.take(3, 10, 11)).toBe(true);
    expect(th.take(3, 12, 12)).toBe(false);
    expect(th.take(3, 15, 16)).toBe(true);
  });
  it('counts the marks in a window without visiting them all', () => {
    const n = 1000, s = Float64Array.from({ length: n }, (_, i) => i), ix = new BlockIndex(s, s);
    expect(ix.startsWithin(100, 199)).toBe(100);
    expect(ix.startsWithin(-5, 2000)).toBe(n);
  });
});

describe('layout', () => {
  it('stacks client lanes above node lanes and fills the height', () => {
    const l = laneLayout([1, 2], [1, 2, 3], 400);
    const ys = l.lanes.map((x) => x.y);
    expect(ys).toEqual([...ys].sort((a, b) => a - b));
    expect(l.lanes.map((x) => x.kind)).toEqual(['client', 'client', 'node', 'node', 'node']);
    const last = l.lanes.at(-1)!;
    expect(last.y + last.h / 2).toBeCloseTo(400);
    expect(l.nodeY(3)).toBe(last.y);
    expect(l.laneAt(last.y)).toBe(last);
  });
  it('measures distance to a segment', () => {
    expect(segmentDistance(5, 5, 0, 0, 10, 0)).toBe(5);
    expect(segmentDistance(-3, 4, 0, 0, 10, 0)).toBe(5);
    expect(segmentDistance(3, 4, 0, 0, 0, 0)).toBe(5);
  });
});
