import type { Beat } from '../types';

/** Index of the last line that has happened by `t`, or -1. */
export function currentBeat(beats: Beat[], t: number): number {
  let i = -1;
  while (i + 1 < beats.length && beats[i + 1]!.t <= t) i++;
  return i;
}

/** The first line worth stopping at after `from`, up to and including `to`, or -1. */
export const nextTurn = (beats: Beat[], from: number, to: number) => beats.findIndex((b) => b.weight !== 'note' && b.t > from && b.t <= to);

/** How long to hold the picture while these lines are read. A story with many stops hurries. */
export function dwellMs(texts: string[], turns: number): number {
  const read = Math.min(3500, 900 + 28 * texts.join(' ').length);
  return read * Math.min(1, 12 / Math.max(1, turns));
}

/** A long story without its small print. */
export const digest = (beats: Beat[], max: number) => (beats.length <= max ? beats : beats.filter((b) => b.weight !== 'note'));
