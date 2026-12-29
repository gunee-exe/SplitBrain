import type { HuntResult, Scenario } from '../types';
import { EngineCrash } from './core';

export interface HuntEngine { hunt(bugs: string[], from: string, count: number): Promise<HuntResult> }
export interface Batch { from: string; count: number }

const SEED_END = 1n << 64n;
const MAX_BATCH = 2000;

/** Cuts the seed range into batches that each take roughly `targetMs`. */
export class SeedAllocator {
  private at: bigint;
  private readonly end: bigint;
  private size = 4;
  constructor(from: string, limit: number, private readonly targetMs: number) {
    this.at = BigInt(from);
    const end = this.at + BigInt(limit);
    this.end = end < SEED_END ? end : SEED_END;
  }
  next(): Batch | null {
    const left = this.end - this.at;
    if (left <= 0n) return null;
    const count = left < BigInt(this.size) ? Number(left) : this.size;
    const from = String(this.at);
    this.at += BigInt(count);
    return { from, count };
  }
  observe(tried: number, ms: number) {
    const ideal = (this.targetMs * tried) / Math.max(ms, 0.05);
    const next = Math.min(Math.max(ideal, this.size / 4), this.size * 4);
    this.size = Math.min(MAX_BATCH, Math.max(1, Math.round(next)));
  }
}

export interface HuntProgress { tried: number; ms: number; batch: Batch }
export interface HuntOutcome { tried: number; ms: number; found: Scenario | null; rule: string | null; stopped: 'found' | 'crashed' | 'limit' | 'aborted'; /** The seed whose run crashed the engine. */ crashed: string | null }
export interface HuntOptions {
  engines: HuntEngine[]; bugs: string[]; from: string; limit: number;
  targetMs?: number; signal?: AbortSignal; onProgress?: (p: HuntProgress) => void;
}

/** A batch that crashes the engine holds a first seed that does; everything before it is fine. */
async function firstCrash(engine: HuntEngine, bugs: string[], batch: Batch): Promise<string> {
  const from = BigInt(batch.from);
  let good = 0, bad = batch.count; // the first `good` seeds run through, the first `bad` do not
  while (bad - good > 1) {
    const mid = (good + bad) >> 1;
    const ok = await engine.hunt(bugs, batch.from, mid).then(() => true, () => false);
    if (ok) good = mid; else bad = mid;
  }
  return String(from + BigInt(good));
}

/** Runs batches on all engines. The answer is the lowest failing seed, whatever the workers' speeds. */
export async function runHunt(o: HuntOptions): Promise<HuntOutcome> {
  const alloc = new SeedAllocator(o.from, o.limit, o.targetMs ?? 60);
  const started = performance.now();
  let tried = 0;
  const hits: { from: bigint; scenario: Scenario; rule: string | null }[] = [];
  const crashes: bigint[] = [];
  let failed = false, crashing = false;

  const work = async (engine: HuntEngine) => {
    // Once something is found no new batch starts, but earlier ones in flight still finish.
    while (!hits.length && !crashing && !failed && !o.signal?.aborted) {
      const batch = alloc.next();
      if (!batch) return;
      const t = performance.now();
      let r: HuntResult;
      try { r = await engine.hunt(o.bugs, batch.from, batch.count); } catch (e) {
        if (!(e instanceof EngineCrash)) { failed = true; throw e; }
        crashing = true;
        crashes.push(BigInt(await firstCrash(engine, o.bugs, batch)));
        return;
      }
      alloc.observe(r.tried, performance.now() - t);
      if (o.signal?.aborted) return;
      tried += r.tried;
      if (r.found) hits.push({ from: BigInt(batch.from), scenario: r.found, rule: r.rule });
      o.onProgress?.({ tried, ms: performance.now() - started, batch: { from: batch.from, count: r.tried } });
    }
  };
  await Promise.all(o.engines.map(work));

  const hit = hits.sort((a, b) => (a.from < b.from ? -1 : 1))[0];
  const crashed = crashes.sort((a, b) => (a < b ? -1 : 1))[0];
  return {
    tried, ms: performance.now() - started, found: hit?.scenario ?? null, rule: hit?.rule ?? null,
    crashed: crashed === undefined ? null : String(crashed),
    stopped: hit ? 'found' : crashed !== undefined ? 'crashed' : o.signal?.aborted ? 'aborted' : 'limit',
  };
}
