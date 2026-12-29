import { describe, expect, it } from 'vitest';
import { dare, reasons, withoutMajority } from '../src/model/survival';
import { buildTimeline } from '../src/model/timeline';
import type { Fault } from '../src/types';
import { node, report, scenario } from './helpers';

const crash = (n: number, at_us: number, dur_us: number): Fault => ({ kind: 'crash', node: n, at_us, dur_us });

describe('time without a majority', () => {
  it('counts only the time in which too many are gone at once', () => {
    const s = scenario({ nodes: 3, faults: [crash(1, 100_000, 200_000), crash(2, 200_000, 200_000)] });
    expect(withoutMajority(s)).toBe(100_000);
  });
  it('sees partitions, pauses and one-way cuts as missing links', () => {
    expect(withoutMajority(scenario({ nodes: 3, faults: [{ kind: 'partition', group: [1], at_us: 0, dur_us: 50_000 }] }))).toBe(0);
    expect(withoutMajority(scenario({ nodes: 4, faults: [{ kind: 'partition', group: [1, 2], at_us: 0, dur_us: 50_000 }] }))).toBe(50_000);
    expect(withoutMajority(scenario({ nodes: 2, faults: [{ kind: 'cut-link', from: 1, to: 2, at_us: 0, dur_us: 50_000 }] }))).toBe(50_000);
    expect(withoutMajority(scenario({ nodes: 3, faults: [crash(1, 0, 9000), { kind: 'pause', node: 2, at_us: 0, dur_us: 9000 }] }))).toBe(9000);
  });
  it('ends at the horizon, where everything heals, and gives up on membership changes', () => {
    expect(withoutMajority(scenario({ nodes: 1, horizon_ms: 10, faults: [crash(1, 5000, 90_000)] }))).toBe(5000);
    expect(withoutMajority(scenario({ faults: [crash(1, 0, 10), { kind: 'add-node', node: 4, at_us: 0, dur_us: 10 }] }))).toBeNull();
  });
});

describe('why a run survived', () => {
  const tell = (faults: Fault[], trace = [node(0, 1)], over = {}) => reasons(buildTimeline(report(trace, { scenario: scenario({ faults }), ...over }))).join(' ');
  it('says so when nothing was tried', () => expect(tell([])).toMatch(/no faults yet/i));
  it('explains a standstill as safety, not failure', () => {
    expect(tell([crash(1, 0, 400_000), crash(2, 0, 400_000)])).toMatch(/400 ms no majority/);
  });
  it('points at an old leader that ruled over nobody', () => {
    const trace = [node(0, 1, { role: 'leader', term: 1 }), node(100_000, 2, { role: 'leader', term: 2 }), node(300_000, 1, { term: 2 }), node(400_000, 3)];
    expect(tell([{ kind: 'partition', group: [1], at_us: 50_000, dur_us: 300_000 }], trace)).toMatch(/n1 went on believing it led term 1 for 200 ms/);
  });
  it('mentions entries that were rolled back and requests left without an answer', () => {
    const e = (n: number): [number, string][] => Array.from({ length: n }, () => [1, 'a']);
    const trace = [node(0, 1, { log: { from: 1, entries: e(3) }, commit: 1 }), node(10, 1, { commit: 1, log: { from: 2, entries: [[2, 'b']] } })];
    const history = [{ id: 1, client: 1, op: 'get', key: 'k', arg: null, expect: null, call: 0, done: null, ret: null }];
    const said = tell([crash(1, 1, 1)], trace, { history });
    expect(said).toMatch(/n1 threw away 2 entries/);
    expect(said).toMatch(/1 request never got an answer/);
  });
  it('dares the visitor to try what they have not tried', () => {
    expect(dare(scenario())).toMatch(/cut the leader off/i);
    const next = dare(scenario({ faults: [{ kind: 'partition', group: [1], at_us: 0, dur_us: 1 }] }));
    expect(next).not.toMatch(/cut the leader off/i);
  });
});
