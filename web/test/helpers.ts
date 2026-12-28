import type { NodeDelta, Report, Scenario, TraceEvent } from '../src/types';

export const scenario = (over: Partial<Scenario> = {}): Scenario => ({
  seed: '1', nodes: 3, clients: 1, ops_per_client: 2, keys: 1, horizon_ms: 1000,
  net: { min_us: 1000, max_us: 5000, drop_ppm: 0, dup_ppm: 0 },
  disk: { min_us: 100, max_us: 500 }, snapshot_every: 0, bugs: [], faults: [], ...over,
});

export const node = (t: number, n: number, over: Partial<NodeDelta> = {}): NodeDelta => ({
  t, k: 'node', n, up: true, role: 'follower', term: 0, vote: null, commit: 0, applied: 0, snap: 0, voters: [1, 2, 3], ...over,
});

export const report = (trace: TraceEvent[], over: Partial<Report> = {}): Report => ({
  scenario: scenario(), hash: '0'.repeat(16), violation: null, history: [], trace,
  stats: { events: trace.length, messages: 0, dropped: 0, elections: 0, crashes: 0, fsyncs: 0, ops_ok: 0, ops_total: 0, end_us: trace.at(-1)?.t ?? 0 },
  ...over,
});
