import type { HistoryOp, LogEntry, NodeDelta, Report, Role } from '../types';
import { BlockIndex, type Window } from './view';

export interface NodeState extends Omit<NodeDelta, 'k' | 'log'> {
  /** Index of `log[0]`; everything before it lives in the snapshot. */
  logStart: number;
  log: LogEntry[];
}
export interface Segment { t0: number; t1: number; role: Role; term: number; up: boolean }
export interface Track { deltas: NodeDelta[]; segments: Segment[] }
export interface Msg {
  id: number; from: number; to: number; type: string; term: number; info: string;
  t0: number; t1: number;
  /** `recv`, `in-flight`, or why it was dropped. */
  fate: string;
  dup: number | null;
}
export interface OpSpan extends HistoryOp { t0: number; t1: number; open: boolean; tries: { t: number; to: number }[] }
export interface FaultSpan { i: number; t0: number; t1: number }

const KEYFRAME = 64;

/** The log after `d`, given the log before it. Never mutates its input. */
function applyLog(log: LogEntry[], start: number, d: NodeDelta): { log: LogEntry[]; logStart: number } {
  let out = log, s = start;
  if (d.log) {
    if (d.log.from < s || d.log.from > s + out.length) { s = d.log.from; out = d.log.entries; }
    else out = [...out.slice(0, d.log.from - s), ...d.log.entries];
  }
  if (d.snap + 1 > s) { out = out.slice(d.snap + 1 - s); s = d.snap + 1; }
  return { log: out, logStart: s };
}

/** Index of the last element ≤ t, or -1. */
function lastAtOrBefore(xs: ArrayLike<number>, t: number): number {
  let lo = 0, hi = xs.length;
  while (lo < hi) { const m = (lo + hi) >> 1; if (xs[m]! <= t) lo = m + 1; else hi = m; }
  return lo - 1;
}

export const nextStop = (stops: Float64Array, t: number): number | null => stops[lastAtOrBefore(stops, t) + 1] ?? null;
export const prevStop = (stops: Float64Array, t: number): number | null => {
  const i = lastAtOrBefore(stops, t);
  return i < 0 ? null : (stops[i]! < t ? stops[i]! : (stops[i - 1] ?? null));
};

class Folder {
  private readonly times: Float64Array;
  private readonly frames: { log: LogEntry[]; logStart: number }[] = [];
  constructor(private readonly deltas: NodeDelta[]) {
    this.times = Float64Array.from(deltas, (d) => d.t);
    let cur = { log: [] as LogEntry[], logStart: 1 };
    deltas.forEach((d, i) => {
      cur = applyLog(cur.log, cur.logStart, d);
      if (i % KEYFRAME === 0) this.frames.push(cur);
    });
  }
  at(t: number): NodeState | null {
    const i = lastAtOrBefore(this.times, t);
    if (i < 0) return null;
    const f = Math.floor(i / KEYFRAME);
    let cur = this.frames[f]!;
    for (let j = f * KEYFRAME + 1; j <= i; j++) cur = applyLog(cur.log, cur.logStart, this.deltas[j]!);
    const { k: _k, log: _log, ...rest } = this.deltas[i]!;
    return { ...rest, ...cur };
  }
}

export interface Timeline {
  report: Report;
  end: number;
  nodeIds: number[];
  clientIds: number[];
  tracks: Map<number, Track>;
  messages: Msg[];
  messageIndex: BlockIndex;
  ops: OpSpan[];
  faults: FaultSpan[];
  /** Distinct event times, and the subset worth jumping to. */
  stops: Float64Array;
  majors: Float64Array;
  /** When the run became wrong, if it did. */
  moment: number | null;
  /** A window that tells the story. */
  focus: Window;
  nodeAt(id: number, t: number): NodeState | null;
  stateAt(t: number): (NodeState | null)[];
}

export function buildTimeline(report: Report): Timeline {
  const { trace, scenario, history, violation } = report;
  const end = Math.max(report.stats.end_us, trace.at(-1)?.t ?? 0, 1);

  const tracks = new Map<number, Track>();
  for (let n = 1; n <= scenario.nodes; n++) tracks.set(n, { deltas: [], segments: [] });
  const messages: Msg[] = [];
  const byId = new Map<number, Msg>();
  const tries = new Map<number, { t: number; to: number }[]>();
  const faultSpans = new Map<number, FaultSpan>();
  const majors = new Set<number>();
  // A lost message has no arrival, so it is drawn as a stub as long as a typical flight.
  const stub = Math.max(1, (scenario.net.min_us + scenario.net.max_us) / 2) * 0.55;

  for (const e of trace) {
    switch (e.k) {
      case 'node': {
        let tr = tracks.get(e.n);
        if (!tr) tracks.set(e.n, (tr = { deltas: [], segments: [] }));
        tr.deltas.push(e);
        const last = tr.segments.at(-1);
        if (!last || last.role !== e.role || last.term !== e.term || last.up !== e.up) {
          if (last && ((e.role === 'leader' && last.role !== 'leader') || last.up !== e.up)) majors.add(e.t);
          if (last) last.t1 = e.t;
          if (last && last.t0 === e.t) tr.segments.pop();
          tr.segments.push({ t0: e.t, t1: end, role: e.role, term: e.term, up: e.up });
        }
        break;
      }
      case 'send': {
        const m: Msg = {
          id: e.id, from: e.from, to: e.to, type: e.type, term: e.term, info: e.info,
          t0: e.t, t1: e.arrive ?? e.t + stub, fate: 'in-flight', dup: null,
        };
        messages.push(m);
        byId.set(e.id, m);
        break;
      }
      case 'recv': {
        const m = byId.get(e.id);
        if (!m) break;
        if (m.fate === 'recv') m.dup = e.t;
        else { m.fate = 'recv'; m.t1 = e.t; }
        break;
      }
      case 'drop': {
        const m = byId.get(e.id);
        if (!m || m.fate === 'recv') break;
        m.fate = e.why;
        // Dropped on arrival: the line reaches the lane. Lost on the way: keep the stub.
        m.t1 = Math.max(e.t, m.t0 + stub * (e.t > m.t0 ? 0 : 1));
        break;
      }
      case 'fault': {
        const f = faultSpans.get(e.i);
        if (e.on && !f) faultSpans.set(e.i, { i: e.i, t0: e.t, t1: end });
        else if (!e.on && f) f.t1 = e.t;
        majors.add(e.t);
        break;
      }
      case 'invoke': {
        const list = tries.get(e.op);
        if (list) list.push({ t: e.t, to: e.to }); else tries.set(e.op, [{ t: e.t, to: e.to }]);
        break;
      }
      case 'violation': majors.add(e.t); break;
      case 'return': break;
    }
  }
  // Faults the run never reached (it stopped at the violation) still belong to the scenario.
  scenario.faults.forEach((f, i) => {
    if (!faultSpans.has(i)) faultSpans.set(i, { i, t0: f.at_us, t1: f.at_us + f.dur_us });
  });

  const ops: OpSpan[] = history.map((h) => ({
    ...h, t0: h.call, t1: h.done ?? end, open: h.done === null, tries: tries.get(h.id) ?? [],
  }));
  const clientIds = [...new Set([...Array.from({ length: scenario.clients }, (_, i) => i + 1), ...history.map((h) => h.client)])].sort((a, b) => a - b);

  const culprits = violation ? ops.filter((o) => violation.ops.includes(o.id)) : [];
  let moment: number | null = null;
  if (violation) {
    // The history checker runs after the fact; the run went wrong when the last culprit was answered.
    const replies = culprits.filter((o) => !o.open).map((o) => o.t1);
    moment = violation.rule === 'linearizability' && replies.length ? Math.max(...replies) : violation.t;
    majors.add(moment);
  }

  const folders = new Map([...tracks].map(([id, tr]) => [id, new Folder(tr.deltas)]));
  const nodeIds = [...tracks.keys()].sort((a, b) => a - b);
  const nodeAt = (id: number, t: number) => folders.get(id)?.at(t) ?? null;
  const sorted = (xs: Iterable<number>) => Float64Array.from(new Set(xs)).sort();

  return {
    report, end, nodeIds, clientIds, tracks, messages, ops,
    messageIndex: new BlockIndex(Float64Array.from(messages, (m) => m.t0), Float64Array.from(messages, (m) => Math.max(m.t1, m.dup ?? 0))),
    faults: [...faultSpans.values()].sort((a, b) => a.i - b.i),
    stops: sorted(trace.map((e) => e.t)), majors: sorted(majors),
    moment, focus: focusOf(moment, culprits, report, end), nodeAt,
    stateAt: (t) => nodeIds.map((id) => nodeAt(id, t)),
  };
}

function focusOf(moment: number | null, culprits: OpSpan[], report: Report, end: number): Window {
  if (moment === null) return { t0: 0, t1: end };
  const { faults } = report.scenario;
  let from = Math.min(moment, ...culprits.map((o) => o.t0));
  // In a minimal scenario every fault is part of the story; in a raw one most are noise.
  if (faults.length <= 4) from = Math.min(from, ...faults.map((f) => f.at_us));
  if (from > moment - 40_000 && !culprits.length) from = moment - 400_000;
  const span = moment - from;
  return { t0: Math.max(0, from - span * 0.08), t1: Math.min(end, moment + Math.max(span * 0.12, 1)) };
}
