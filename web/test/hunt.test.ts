import { describe, expect, it } from 'vitest';
import { EngineCrash } from '../src/engine/core';
import { SeedAllocator, runHunt, type HuntEngine } from '../src/engine/hunt';
import type { HuntResult } from '../src/types';
import { scenario } from './helpers';

const later = (ms: number) => new Promise((r) => setTimeout(r, ms));

/** Fails exactly on the given seeds; `delay` lets a test make one worker slow. */
const fake = (bad: string[], delay = 0, seen: bigint[] = []): HuntEngine => ({
  async hunt(_bugs, from, count): Promise<HuntResult> {
    await later(delay);
    for (let i = 0; i < count; i++) {
      const seed = BigInt(from) + BigInt(i);
      seen.push(seed);
      if (bad.includes(String(seed))) return { tried: i + 1, found: scenario({ seed: String(seed) }), rule: 'election-safety' };
    }
    return { tried: count, found: null, rule: null };
  },
});

describe('SeedAllocator', () => {
  it('hands out contiguous batches beyond 2^53 and respects the limit', () => {
    const a = new SeedAllocator('9007199254740993', 100, 40);
    const x = a.next()!;
    expect(x.from).toBe('9007199254740993');
    let next = BigInt(x.from) + BigInt(x.count), total = x.count;
    for (let b = a.next(); b; b = a.next()) { expect(b.from).toBe(String(next)); next += BigInt(b.count); total += b.count; }
    expect(total).toBe(100);
  });
  it('grows batches when seeds are fast and shrinks them when slow', () => {
    const a = new SeedAllocator('0', 1e9, 40);
    const first = a.next()!.count;
    for (let i = 0; i < 6; i++) a.observe(1000, 10);
    const fast = a.next()!.count;
    expect(fast).toBeGreaterThan(first);
    for (let i = 0; i < 12; i++) a.observe(10, 400);
    expect(a.next()!.count).toBeLessThan(fast);
    for (let i = 0; i < 20; i++) a.observe(1, 5000);
    expect(a.next()!.count).toBe(1);
  });
});

describe('runHunt', () => {
  it('tries every seed exactly once across workers', async () => {
    const seen: bigint[] = [];
    const r = await runHunt({ engines: [fake([], 1, seen), fake([], 0, seen), fake([], 2, seen)], bugs: [], from: '5', limit: 500 });
    expect(r).toMatchObject({ tried: 500, found: null, stopped: 'limit' });
    expect(new Set(seen).size).toBe(500);
    expect(seen.length).toBe(500);
  });
  it('reports the lowest failing seed even if a faster worker finds a later one first', async () => {
    const r = await runHunt({ engines: [fake(['3', '9', '12'], 30), fake(['3', '9', '12'], 0)], bugs: [], from: '0', limit: 100 });
    expect(r.found?.seed).toBe('3');
    expect(r.rule).toBe('election-safety');
    expect(r.stopped).toBe('found');
  });
  it('reports live progress and can be aborted', async () => {
    const ctl = new AbortController();
    const ticks: number[] = [];
    const r = await runHunt({
      engines: [fake([], 1)], bugs: [], from: '0', limit: 1e9, signal: ctl.signal,
      onProgress: (p) => { ticks.push(p.tried); if (ticks.length === 5) ctl.abort(); },
    });
    expect(r.stopped).toBe('aborted');
    expect(r.tried).toBe(ticks.at(-1));
    expect(ticks).toEqual([...ticks].sort((a, b) => a - b));
  });
  it('names the first seed that crashes the engine, wherever it sits in its batch', async () => {
    for (const bad of [0n, 1n, 77n, 499n]) {
      const seen = { calls: 0 };
      const engine: HuntEngine = {
        async hunt(_b, from, count) {
          seen.calls++;
          const at = bad - BigInt(from);
          if (at >= 0n && at < BigInt(count)) throw new EngineCrash('trap');
          return { tried: count, found: null, rule: null };
        },
      };
      const r = await runHunt({ engines: [engine, engine], bugs: [], from: '0', limit: 500 });
      expect(r).toMatchObject({ stopped: 'crashed', crashed: String(bad), found: null });
      expect(seen.calls).toBeLessThan(200);
    }
  });
  it('prefers a failing seed below a crashing one', async () => {
    const engine: HuntEngine = {
      async hunt(_b, from, count) {
        if (BigInt(from) <= 2n && 2n < BigInt(from) + BigInt(count)) return { tried: 1, found: scenario({ seed: '2' }), rule: 'x' };
        throw new EngineCrash('trap');
      },
    };
    expect((await runHunt({ engines: [engine, engine], bugs: [], from: '0', limit: 100 })).found?.seed).toBe('2');
  });
  it('does not swallow an engine failure', async () => {
    const broken: HuntEngine = { hunt: () => Promise.reject(new Error('trap')) };
    await expect(runHunt({ engines: [broken, fake([])], bugs: [], from: '0', limit: 1000 })).rejects.toThrow('trap');
  });
  it('stops at the top of the u64 range', async () => {
    const r = await runHunt({ engines: [fake([])], bugs: [], from: '18446744073709551610', limit: 100 });
    expect(r.tried).toBe(6);
  });
});
