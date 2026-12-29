import { describe, expect, it } from 'vitest';
import { addFault, blankFault, faultLabel, removeFault, sameScenario, sizeOf, updateFault, withNodes } from '../src/model/scenario';
import type { Scenario } from '../src/types';
import { scenario } from './helpers';

describe('scenario editing', () => {
  it('never mutates, and keeps faults in time order', () => {
    const a = scenario();
    const b = addFault(a, { at_us: 500, dur_us: 1, kind: 'crash', node: 1 });
    const c = addFault(b, { at_us: 100, dur_us: 1, kind: 'pause', node: 2 });
    expect(a.faults).toHaveLength(0);
    expect(c.faults.map((f) => f.at_us)).toEqual([100, 500]);
    expect(removeFault(c, 0).faults).toEqual(b.faults);
    const moved = updateFault(c, 0, { at_us: 900 });
    expect(moved.scenario.faults[moved.index]).toMatchObject({ at_us: 900, kind: 'pause' });
    expect(moved.index).toBe(1);
  });
  it('clamps a fault to the run', () => {
    const s = scenario({ horizon_ms: 1 });
    const { scenario: r } = updateFault(addFault(s, { at_us: 0, dur_us: 10, kind: 'crash', node: 1 }), 0, { at_us: -50, dur_us: -4 });
    expect(r.faults[0]!.at_us).toBe(0);
    expect(r.faults[0]!.dur_us).toBeGreaterThan(0);
  });
  it('removing nodes removes or trims the faults that mention them', () => {
    let s = scenario({ nodes: 5 });
    s = addFault(s, { at_us: 1, dur_us: 1, kind: 'crash', node: 5 });
    s = addFault(s, { at_us: 2, dur_us: 1, kind: 'partition', group: [1, 4, 5] });
    s = addFault(s, { at_us: 3, dur_us: 1, kind: 'cut-link', from: 1, to: 4 });
    s = addFault(s, { at_us: 4, dur_us: 1, kind: 'partition', group: [4, 5] });
    expect(withNodes(s, 3).faults).toEqual([{ at_us: 2, dur_us: 1, kind: 'partition', group: [1] }]);
  });
  it('keeps faults about a spare node that an add-node fault introduces', () => {
    let s = addFault(scenario({ nodes: 4 }), { at_us: 1, dur_us: 1, kind: 'add-node', node: 5 });
    s = addFault(s, { at_us: 2, dur_us: 1, kind: 'crash', node: 5 });
    s = addFault(s, { at_us: 3, dur_us: 1, kind: 'crash', node: 4 });
    expect(withNodes(s, 3).faults.map((f) => f.at_us)).toEqual([1, 2]);
  });
  it('makes a sensible new fault of every kind', () => {
    for (const k of ['crash', 'partition', 'cut-link', 'pause', 'clock-rate', 'slow'] as const) {
      const f = blankFault(k, 1000, scenario());
      expect(f.kind).toBe(k);
      expect(f.at_us).toBe(1000);
      expect(faultLabel(f)).not.toContain('undefined');
    }
  });
  it('compares scenarios by content, not by the key order an engine happens to use', () => {
    const a = scenario({ faults: [{ at_us: 1, dur_us: 2, kind: 'crash', node: 1 }] });
    const flipped = Object.fromEntries(Object.entries(a).reverse()) as unknown as Scenario;
    flipped.faults = [{ node: 1, kind: 'crash', dur_us: 2, at_us: 1 }];
    expect(sameScenario(a, flipped)).toBe(true);
    expect(sameScenario(a, { ...a, seed: '2' })).toBe(false);
    expect(sameScenario(a, null)).toBe(false);
  });
  it('sizes a scenario for before/after', () => {
    expect(sizeOf(scenario({ clients: 3, ops_per_client: 7 }))).toEqual({ faults: 0, nodes: 3, clients: 3, ops: 21, ms: 1000 });
  });
});
