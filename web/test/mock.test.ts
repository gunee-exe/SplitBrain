import { describe, expect, it } from 'vitest';
import { MockCore } from '../src/engine/mock';
import { buildTimeline } from '../src/model/timeline';
import type { Report, Scenario } from '../src/types';

const core = new MockCore();

/** What any trace must satisfy to be drawable; also a check of our reading of the contract. */
function checkTrace(r: Report) {
  let last = 0;
  const sent = new Set<number>();
  for (const e of r.trace) {
    expect(e.t).toBeGreaterThanOrEqual(last);
    last = e.t;
    if (e.k === 'send') sent.add(e.id);
    if (e.k === 'recv' || e.k === 'drop') expect(sent.has(e.id)).toBe(true);
    if (e.k === 'fault') expect(r.scenario.faults[e.i]).toBeDefined();
  }
}

describe('MockCore fixture', () => {
  it('is deterministic', () => {
    const s = core.generate('42', ['stale-read']);
    expect(core.run(s)).toEqual(core.run(s));
  });
  it('makes well-formed traces', () => {
    for (let i = 0; i < 20; i++) checkTrace(core.run(core.generate(String(i), [])));
  });
  it('never fails without a bug', () => {
    expect(core.hunt([], '0', 150)).toMatchObject({ tried: 150, found: null });
  });
  it.each(['stale-read', 'quorum-off-by-one'])('finds %s and shrinks it to something smaller that still fails', (bug) => {
    const h = core.hunt([bug], '0', 3000);
    expect(h.found).not.toBeNull();
    const before = core.run(h.found!);
    expect(before.violation?.rule).toBe(h.rule);
    core.shrinkStart(h.found!);
    let p = core.shrinkStep(10), s: Scenario = p.scenario;
    for (let i = 0; !p.done && i < 1000; i++) { p = core.shrinkStep(10); s = p.scenario; }
    const after = core.run(s);
    expect(after.violation?.rule).toBe(h.rule);
    expect(s.faults.length).toBeLessThanOrEqual(h.found!.faults.length);
    expect(after.trace.length).toBeLessThan(before.trace.length);
  });
  it('tells its runs in order, ending with the violation', () => {
    const h = core.hunt(['quorum-off-by-one'], '0', 3000), told = core.account(h.found!);
    expect(told.beats.map((b) => b.t)).toEqual(told.beats.map((b) => b.t).sort((a, b) => a - b));
    expect(told.beats.at(-1)).toMatchObject({ weight: 'broken', kind: 'violation' });
  });
  it('keeps committed prefixes identical across nodes without a bug', () => {
    const r = core.run(core.generate('5', []));
    const tl = buildTimeline(r);
    const nodes = tl.stateAt(tl.end).filter((n) => n !== null);
    const c = Math.min(...nodes.map((n) => n.commit));
    expect(c).toBeGreaterThan(0);
    for (const n of nodes) expect(n.log.slice(0, c)).toEqual(nodes[0]!.log.slice(0, c));
  });
});
