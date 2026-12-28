import type { HuntResult, Scenario } from '../types';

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
export interface HuntOutcome { tried: number; ms: number; found: Scenario | null; rule: string | null; stopped: 'found' | 'limit' | 'aborted' }
export interface HuntOptions {
  engines: HuntEngine[]; bugs: string[]; from: string; limit: number;
  targetMs?: number; signal?: AbortSignal; onProgress?: (p: HuntProgress) => void;
}

/** Runs batches on all engines. The answer is the lowest failing seed, whatever the workers' speeds. */
export async function runHunt(o: HuntOptions): Promise<HuntOutcome> {
  const alloc = new SeedAllocator(o.from, o.limit, o.targetMs ?? 60);
  const started = performance.now();
  let tried = 0;
  const hits: { from: bigint; scenario: Scenario; rule: string | null }[] = [];
  let failed = false;

  const work = async (engine: HuntEngine) => {
    // Once something is found no new batch starts, but earlier ones in flight still finish.
    while (!hits.length && !failed && !o.signal?.aborted) {
      const batch = alloc.next();
      if (!batch) return;
      const t = performance.now();
      const r = await engine.hunt(o.bugs, batch.from, batch.count).catch((e: unknown) => { failed = true; throw e; });
      alloc.observe(r.tried, performance.now() - t);
      if (o.signal?.aborted) return;
      tried += r.tried;
      if (r.found) hits.push({ from: BigInt(batch.from), scenario: r.found, rule: r.rule });
      o.onProgress?.({ tried, ms: performance.now() - started, batch: { from: batch.from, count: r.tried } });
    }
  };
  await Promise.all(o.engines.map(work));

  const hit = hits.sort((a, b) => (a.from < b.from ? -1 : 1))[0];
  return {
    tried, ms: performance.now() - started, found: hit?.scenario ?? null, rule: hit?.rule ?? null,
    stopped: hit ? 'found' : o.signal?.aborted ? 'aborted' : 'limit',
  };
}
