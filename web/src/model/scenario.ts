import type { Fault, FaultKind, Scenario } from '../types';

export type ToolKind = Exclude<FaultKind['kind'], 'add-node' | 'remove-node'>;
export const MIN_FAULT_US = 1000;

const clampFault = (f: Fault, s: Scenario): Fault => {
  const at_us = Math.round(Math.min(Math.max(0, f.at_us), s.horizon_ms * 1000));
  return { ...f, at_us, dur_us: Math.round(Math.max(MIN_FAULT_US, f.dur_us)) };
};

const place = (s: Scenario, faults: Fault[], f: Fault): { scenario: Scenario; index: number } => {
  const later = faults.findIndex((x) => x.at_us > f.at_us);
  const index = later < 0 ? faults.length : later;
  return { scenario: { ...s, faults: [...faults.slice(0, index), f, ...faults.slice(index)] }, index };
};

export const insertFault = (s: Scenario, f: Fault) => place(s, s.faults, clampFault(f, s));
export const addFault = (s: Scenario, f: Fault): Scenario => place(s, s.faults, f).scenario;
export const removeFault = (s: Scenario, i: number): Scenario => ({ ...s, faults: s.faults.filter((_, j) => j !== i) });

/** Returns the new index too, since the list stays in time order. */
export function updateFault(s: Scenario, i: number, patch: Partial<Fault>): { scenario: Scenario; index: number } {
  const next = clampFault({ ...s.faults[i]!, ...patch } as Fault, s);
  return place(s, s.faults.filter((_, j) => j !== i), next);
}

export function withNodes(s: Scenario, nodes: number): Scenario {
  const spares = new Set(s.faults.flatMap((f) => (f.kind === 'add-node' && f.node > s.nodes ? [f.node] : [])));
  const ok = (n: number) => n <= nodes || spares.has(n);
  const faults = s.faults.flatMap((f): Fault[] => {
    switch (f.kind) {
      case 'partition': {
        const group = f.group.filter(ok);
        return group.length && group.length < nodes ? [{ ...f, group }] : [];
      }
      case 'cut-link': return ok(f.from) && ok(f.to) ? [f] : [];
      default: return ok(f.node) ? [f] : [];
    }
  });
  return { ...s, nodes, faults };
}

export function blankFault(kind: ToolKind, at: number, s: Scenario, node = 1): Fault {
  const base = { at_us: Math.round(at), dur_us: 300_000 };
  const other = node === 1 ? Math.min(2, s.nodes) : 1;
  switch (kind) {
    case 'partition': return { ...base, kind, group: [node] };
    case 'cut-link': return { ...base, kind, from: node, to: other };
    case 'clock-rate': return { ...base, kind, node, permille: 2000 };
    case 'slow': return { ...base, kind, node, extra_us: 50_000 };
    default: return { ...base, kind, node };
  }
}

export const FAULT_NAMES: Record<FaultKind['kind'], string> = {
  crash: 'Crash', partition: 'Partition', 'cut-link': 'Cut link', pause: 'Pause',
  'clock-rate': 'Clock', slow: 'Slow', 'add-node': 'Add node', 'remove-node': 'Remove node',
};

export function faultLabel(f: Fault): string {
  switch (f.kind) {
    case 'crash': return `crash n${f.node}`;
    case 'partition': return `partition {${f.group.join(',')}}`;
    case 'cut-link': return `cut n${f.from}→n${f.to}`;
    case 'pause': return `pause n${f.node}`;
    case 'clock-rate': return `clock n${f.node} ×${f.permille / 1000}`;
    case 'slow': return `slow n${f.node} +${Math.round(f.extra_us / 100) / 10} ms`;
    case 'add-node': return `add n${f.node}`;
    case 'remove-node': return `remove n${f.node}`;
  }
}

/** Nodes whose lanes a fault is drawn on. */
export const faultNodes = (f: Fault): number[] => (f.kind === 'partition' ? f.group : f.kind === 'cut-link' ? [f.from, f.to] : [f.node]);

const canonical = (x: unknown): unknown => (Array.isArray(x) ? x.map(canonical)
  : typeof x === 'object' && x !== null ? Object.entries(x).sort(([a], [b]) => (a < b ? -1 : 1)).map(([k, v]) => [k, canonical(v)]) : x);
export const sameScenario = (a: Scenario | null, b: Scenario | null) => JSON.stringify(canonical(a)) === JSON.stringify(canonical(b));

export interface Size { faults: number; nodes: number; clients: number; ops: number; ms: number }
export const sizeOf = (s: Scenario): Size => ({
  faults: s.faults.length, nodes: s.nodes, clients: s.clients, ops: s.clients * s.ops_per_client, ms: s.horizon_ms,
});
