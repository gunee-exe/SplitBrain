import { describe, expect, it } from 'vitest';
import { findOpening } from '../src/model/opening';
import type { Fault, Scenario } from '../src/types';
import { report, scenario } from './helpers';

const crash: Fault = { kind: 'crash', node: 1, at_us: 0, dur_us: 1 };
const engine = (make: (n: number) => Partial<Scenario>, broken: string[] = []) => ({
  generate: async (seed: string) => scenario({ seed, ...make(Number(seed)) }),
  run: async (s: Scenario) => {
    const r = report([], { scenario: s, violation: broken.includes(s.seed) ? { rule: 'x', t: 0, detail: '', nodes: [], ops: [] } : null });
    r.stats.elections = 2;
    return r;
  },
});

describe('the run the page opens on', () => {
  it('has three nodes, a few faults and a happy end', async () => {
    const e = engine((n) => ({ nodes: n < 5 ? 2 : 3, faults: n === 5 ? [] : [crash, { ...crash, at_us: 900_000 }] }), ['6']);
    expect((await findOpening(e, [], '1')).scenario.seed).toBe('7');
  });
  it('keeps only a few of many faults, spread over the run', async () => {
    const many = Array.from({ length: 50 }, (_, i): Fault => ({ ...crash, at_us: i * 1000, dur_us: 1000 + (i % 7) }));
    const { scenario: s } = await findOpening(engine(() => ({ nodes: 3, clients: 9, faults: many })), [], '1');
    expect(s.faults.length).toBeLessThanOrEqual(3);
    expect(s.faults.length).toBeGreaterThan(1);
    expect(s.faults.at(-1)!.at_us - s.faults[0]!.at_us).toBeGreaterThan(20_000);
    expect(s.clients).toBeLessThanOrEqual(3);
  });
  it('settles for any run with a real majority, never for two nodes', async () => {
    const e = engine((n) => ({ nodes: n === 9 ? 5 : 2, faults: [crash] }));
    expect((await findOpening(e, [], '1')).scenario.nodes).toBe(5);
  });
  it('makes one if the seeds offer none', async () => {
    const got = await findOpening(engine(() => ({ nodes: 1 })), [], '1');
    expect(got.scenario.nodes).toBe(3);
  });
});
