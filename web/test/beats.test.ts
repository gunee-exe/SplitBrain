import { describe, expect, it } from 'vitest';
import { currentBeat, digest, dwellMs, nextTurn } from '../src/model/beats';
import type { Beat, Weight } from '../src/types';

const beat = (t: number, weight: Weight = 'note', text = 'x'): Beat => ({ t, text, weight, kind: 'log', nodes: [], op: null });
const beats = [beat(10), beat(20, 'turn'), beat(20, 'turn'), beat(30), beat(40, 'broken')];

describe('following a story', () => {
  it('knows the current line: the last one that has happened', () => {
    expect([0, 10, 19, 20, 35, 99].map((t) => currentBeat(beats, t))).toEqual([-1, 0, 0, 2, 3, 4]);
  });
  it('finds the next turning point the playhead is about to cross, once', () => {
    expect(nextTurn(beats, 0, 100)).toBe(1);
    expect(nextTurn(beats, 20, 100)).toBe(4);
    expect(nextTurn(beats, 20, 39)).toBe(-1);
    expect(nextTurn(beats, 40, 100)).toBe(-1);
  });
  it('gives longer lines more time, within reason, and less when there are many stops', () => {
    expect(dwellMs(['a short one'], 5)).toBeLessThan(dwellMs(['a rather long one that takes a while to read, honestly'], 5));
    expect(dwellMs(['x'.repeat(5000)], 1)).toBeLessThanOrEqual(3500);
    expect(dwellMs(['same'], 60)).toBeLessThan(dwellMs(['same'], 5));
  });
  it('keeps a long story to its turning points, and a short one whole', () => {
    expect(digest(beats, 10)).toHaveLength(5);
    const long = [...Array.from({ length: 50 }, (_, i) => beat(i)), beat(51, 'turn'), beat(52, 'broken')];
    expect(digest(long, 10).map((b) => b.t)).toEqual([51, 52]);
  });
});
