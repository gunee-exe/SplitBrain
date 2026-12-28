import { describe, expect, it } from 'vitest';
import { buildTimeline, nextStop, prevStop } from '../src/model/timeline';
import type { LogEntry, TraceEvent } from '../src/types';
import { node, report, scenario } from './helpers';

const L = (...xs: [number, string][]): LogEntry[] => xs;

describe('folding node deltas', () => {
  it('is empty before the first delta and exact at its instant', () => {
    const tl = buildTimeline(report([node(100, 1, { term: 1 })]));
    expect(tl.nodeAt(1, 99)).toBeNull();
    expect(tl.nodeAt(1, 100)?.term).toBe(1);
    expect(tl.nodeAt(2, 100)).toBeNull();
  });

  it('keeps the log when a delta omits it, and replaces from an index when present', () => {
    const tl = buildTimeline(report([
      node(0, 1, { log: { from: 1, entries: L([1, 'noop'], [1, 'a'], [1, 'b']) } }),
      node(10, 1, { commit: 1 }),
      node(20, 1, { term: 2, log: { from: 2, entries: L([2, 'x']) } }),
      node(30, 1, { term: 2, log: { from: 2, entries: [] } }),
    ]));
    expect(tl.nodeAt(1, 10)?.log.map((e) => e[1])).toEqual(['noop', 'a', 'b']);
    expect(tl.nodeAt(1, 20)?.log).toEqual(L([1, 'noop'], [2, 'x']));
    expect(tl.nodeAt(1, 30)?.log).toEqual(L([1, 'noop']));
    expect(tl.nodeAt(1, 10)?.log).toHaveLength(3); // seeking back is unaffected
  });

  it('drops the prefix covered by a snapshot, and restarts after an installed one', () => {
    const tl = buildTimeline(report([
      node(0, 1, { log: { from: 1, entries: L([1, 'a'], [1, 'b'], [1, 'c']) } }),
      node(10, 1, { snap: 2 }),
      node(20, 1, { snap: 9, log: { from: 10, entries: L([3, 'z']) } }),
      node(30, 1, { snap: 20 }),
    ]));
    expect(tl.nodeAt(1, 10)).toMatchObject({ logStart: 3, log: L([1, 'c']) });
    expect(tl.nodeAt(1, 20)).toMatchObject({ logStart: 10, log: L([3, 'z']) });
    expect(tl.nodeAt(1, 30)).toMatchObject({ logStart: 21, log: [] });
  });

  it('keyframed seeks agree with a plain fold everywhere, in any order', () => {
    const trace: TraceEvent[] = [];
    const reference: string[] = [];
    let log: string[] = [];
    let x = 7;
    for (let i = 0; i < 1000; i++) {
      x = (x * 1103515245 + 12345) % 2147483648;
      if (x % 3 === 0) trace.push(node(i, 1, { commit: i }));
      else {
        const from = 1 + (x % (log.length + 1));
        log = [...log.slice(0, from - 1), `e${i}`];
        trace.push(node(i, 1, { log: { from, entries: [[1, `e${i}`]] } }));
      }
      reference.push(log.join());
    }
    const tl = buildTimeline(report(trace));
    for (let j = 0; j < 1000; j++) {
      const t = (j * 617) % 1000;
      expect(tl.nodeAt(1, t)?.log.map((e) => e[1]).join()).toBe(reference[t]);
    }
  });

  it('uses the last of several deltas at one instant', () => {
    const tl = buildTimeline(report([node(5, 1, { term: 1 }), node(5, 1, { term: 2 })]));
    expect(tl.nodeAt(1, 5)?.term).toBe(2);
  });
});

describe('lane segments', () => {
  it('merges deltas that do not change role, term or liveness', () => {
    const tl = buildTimeline(report([
      node(0, 1), node(10, 1, { commit: 1 }), node(20, 1, { role: 'leader', term: 1 }), node(30, 1, { up: false, term: 1 }), node(50, 2),
    ]));
    expect(tl.tracks.get(1)!.segments).toEqual([
      { t0: 0, t1: 20, role: 'follower', term: 0, up: true },
      { t0: 20, t1: 30, role: 'leader', term: 1, up: true },
      { t0: 30, t1: 50, role: 'follower', term: 1, up: false },
    ]);
  });

  it('has a lane for every scenario node and for nodes that only appear later', () => {
    const tl = buildTimeline(report([node(0, 1), node(9, 4)], { scenario: scenario({ nodes: 3 }) }));
    expect(tl.nodeIds).toEqual([1, 2, 3, 4]);
  });
});

describe('messages', () => {
  const send = (t: number, id: number, arrive: number | null): TraceEvent =>
    ({ t, k: 'send', id, from: 1, to: 2, type: 'append', term: 1, info: '', arrive });

  it('pairs sends with receptions, losses, duplicates and messages still in flight', () => {
    const tl = buildTimeline(report([
      send(0, 1, 10), send(1, 2, null), send(2, 3, 12), send(3, 4, 99),
      { t: 1, k: 'drop', id: 2, why: 'loss' }, { t: 10, k: 'recv', id: 1 },
      { t: 12, k: 'drop', id: 3, why: 'down' }, { t: 15, k: 'recv', id: 1 }, node(20, 1),
    ]));
    const by = new Map(tl.messages.map((m) => [m.id, m]));
    expect(by.get(1)).toMatchObject({ t0: 0, t1: 10, fate: 'recv', dup: 15 });
    expect(by.get(2)).toMatchObject({ t0: 1, fate: 'loss' });
    expect(by.get(2)!.t1).toBeGreaterThan(1); // a visible stub, not a zero-length line
    expect(by.get(3)).toMatchObject({ t1: 12, fate: 'down' });
    expect(by.get(4)).toMatchObject({ t1: 99, fate: 'in-flight' });
    expect([1, 2, 3, 4].map((id) => by.get(id)!.stub)).toEqual([false, true, false, false]);
  });

  it('lets a message that a partition stopped on arrival reach the lane', () => {
    const tl = buildTimeline(report([send(0, 1, 10), { t: 10, k: 'drop', id: 1, why: 'partition' }]));
    expect(tl.messages[0]).toMatchObject({ t1: 10, fate: 'partition', stub: false });
  });
});

describe('ops and stepping', () => {
  it('uses the history for intervals and the first invoke for the target', () => {
    const tl = buildTimeline(report([
      { t: 5, k: 'invoke', op: 1, client: 2, to: 3 }, { t: 50, k: 'invoke', op: 1, client: 2, to: 1 }, { t: 80, k: 'return', op: 1 }, node(100, 1),
    ], { history: [{ id: 1, client: 2, op: 'put', key: 'k', arg: 'v', expect: null, call: 5, done: 80, ret: 'done' },
      { id: 2, client: 2, op: 'get', key: 'k', arg: null, expect: null, call: 90, done: null, ret: null }] }));
    expect(tl.ops[0]).toMatchObject({ id: 1, t0: 5, t1: 80, open: false, tries: [{ t: 5, to: 3 }, { t: 50, to: 1 }] });
    expect(tl.ops[1]).toMatchObject({ t0: 90, t1: 100, open: true });
  });

  it('steps between distinct event times, and between major ones', () => {
    const tl = buildTimeline(report([node(0, 1), node(10, 1, { commit: 1 }), node(10, 2), node(30, 1, { role: 'leader', term: 1 })]));
    expect([...tl.stops]).toEqual([0, 10, 30]);
    expect(nextStop(tl.stops, 0)).toBe(10);
    expect(nextStop(tl.stops, 30)).toBeNull();
    expect(prevStop(tl.stops, 29)).toBe(10);
    expect(prevStop(tl.stops, 0)).toBeNull();
    expect([...tl.majors]).toEqual([30]);
  });
});

describe('moment and focus', () => {
  it('dates a linearizability violation by the last culprit reply, not by the final check', () => {
    const h = (id: number, call: number, done: number) => ({ id, client: 1, op: 'get', key: 'k', arg: null, expect: null, call, done, ret: { value: null } });
    const tl = buildTimeline(report([node(0, 1), node(90_000, 1)], {
      history: [h(1, 100, 200), h(2, 20_000, 30_000), h(3, 31_000, 40_000)],
      violation: { rule: 'linearizability', t: 90_000, detail: '', nodes: [], ops: [2, 3] },
    }));
    expect(tl.moment).toBe(40_000);
    expect(tl.focus.t0).toBeLessThan(20_000);
    expect(tl.focus.t1).toBeGreaterThan(40_000);
    expect(tl.focus.t1).toBeLessThan(90_000);
  });

  it('dates other violations by the step that broke the invariant', () => {
    const tl = buildTimeline(report([node(0, 1), node(900, 1)], { violation: { rule: 'election-safety', t: 700, detail: '', nodes: [1, 2], ops: [] } }));
    expect(tl.moment).toBe(700);
  });
});
