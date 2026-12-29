import type { Report, Scenario } from '../types';

interface Source { generate(seed: string, bugs: string[]): Promise<Scenario>; run(s: Scenario): Promise<Report> }

const TRIES = 60;
const FAULTS = 3;

/** The same cluster and seed with less going on: the longest fault of each third of the run. */
function calmer(s: Scenario): Scenario {
  const third = (s.horizon_ms * 1000) / FAULTS, last = Math.max(0, ...s.faults.map((f) => f.at_us));
  const part = Math.min(third, (last + 1) / FAULTS);
  const real = s.faults.filter((f) => f.kind !== 'add-node' && f.kind !== 'remove-node');
  const faults = Array.from({ length: FAULTS }, (_, i) =>
    real.filter((f) => Math.floor(f.at_us / part) === i).reduce<Scenario['faults'][number] | null>((a, b) => (a && a.dur_us >= b.dur_us ? a : b), null));
  return { ...s, clients: Math.min(3, s.clients), faults: faults.filter((f) => f !== null) };
}

/**
 * A run to look at before anything has been hunted: three nodes, a few faults, and nothing
 * wrong, so that it both reads at a glance and makes the point that a bug usually hides.
 */
export async function findOpening(engine: Source, bugs: string[], from: string): Promise<Report> {
  let fallback: Scenario | null = null, last: Scenario | null = null;
  for (let i = 0n; i < TRIES; i++) {
    const s = calmer(await engine.generate(String(BigInt.asUintN(64, BigInt(from) + i)), bugs));
    last = s;
    if (s.nodes >= 3) fallback ??= s;
    if (s.nodes !== 3 || s.faults.length < 2) continue;
    const r = await engine.run(s);
    // An election beyond the first shows what the cluster is for.
    if (!r.violation && r.stats.elections >= (i < TRIES / 2 ? 2 : 1) && r.stats.ops_ok === r.stats.ops_total) return r;
  }
  return engine.run(fallback ?? { ...last!, nodes: 3, faults: [] });
}
