import type { Fault, Scenario } from '../types';
import type { Timeline } from './timeline';

const ms = (us: number) => `${Math.max(1, Math.round(us / 1000)).toLocaleString('en-US')} ms`;
const plural = (n: number, one: string, many: string) => (n === 1 ? one : many);

/** Whether some majority of the nodes can still talk, both ways, under these faults. */
function hasMajority(nodes: number, active: Fault[]): boolean {
  const gone = new Set(active.flatMap((f) => (f.kind === 'crash' || f.kind === 'pause' ? [f.node] : [])));
  const linked = (a: number, b: number) => active.every((f) =>
    f.kind === 'partition' ? f.group.includes(a) === f.group.includes(b)
      : f.kind !== 'cut-link' || !((f.from === a && f.to === b) || (f.from === b && f.to === a)));
  // A leader needs a direct line to a majority; there is no forwarding in Raft.
  const ids = Array.from({ length: nodes }, (_, i) => i + 1).filter((n) => !gone.has(n));
  return ids.some((a) => ids.filter((b) => a === b || linked(a, b)).length > nodes / 2);
}

/** Microseconds in which nobody could have led; null where membership changes make it unclear. */
export function withoutMajority(s: Scenario): number | null {
  if (s.faults.some((f) => f.kind === 'add-node' || f.kind === 'remove-node')) return null;
  const horizon = s.horizon_ms * 1000, end = (f: Fault) => Math.min(horizon, f.at_us + f.dur_us);
  const cuts = [...new Set(s.faults.flatMap((f) => [Math.min(horizon, f.at_us), end(f)]))].sort((a, b) => a - b);
  let sum = 0;
  cuts.forEach((t, i) => {
    const next = cuts[i + 1];
    if (next !== undefined && !hasMajority(s.nodes, s.faults.filter((f) => f.at_us <= t && end(f) > t))) sum += next - t;
  });
  return sum;
}

/** Why nothing went wrong, as far as the run itself shows it. The strongest points first. */
export function reasons(tl: Timeline): string[] {
  const { scenario: s } = tl.report, out: string[] = [];
  if (!s.faults.length) return ['No faults yet, so nothing has been put to the test.'];

  const stuck = withoutMajority(s);
  if (stuck) out.push(`For ${ms(stuck)} no majority could talk, so the cluster stood still. It is allowed to stop; it is not allowed to be wrong.`);

  // A leader still in office although a later term already has one.
  const reigns = [...tl.tracks].flatMap(([id, t]) => t.segments.filter((g) => g.up && g.role === 'leader').map((g) => ({ id, ...g })));
  let ghost: { id: number; term: number; us: number } | null = null;
  for (const a of reigns) for (const b of reigns) {
    const us = Math.min(a.t1, b.t1) - Math.max(a.t0, b.t0);
    if (b.term > a.term && us > (ghost?.us ?? 0)) ghost = { id: a.id, term: a.term, us };
  }
  if (ghost) out.push(`n${ghost.id} went on believing it led term ${ghost.term} for ${ms(ghost.us)} after a newer leader was elected. Without a majority behind it, it could not commit or answer anything.`);

  let worst = { id: 0, n: 0 };
  for (const [id, t] of tl.tracks) {
    let n = 0;
    t.deltas.forEach((d, i) => {
      const before = i ? tl.nodeAt(id, t.deltas[i - 1]!.t) : null;
      if (!d.log || !before) return;
      const old = before.log.slice(Math.max(0, d.log.from - before.logStart));
      const kept = old.findIndex((e, k) => { const now = d.log!.entries[k]; return !now || now[0] !== e[0] || now[1] !== e[1]; });
      if (kept >= 0) n += old.length - kept;
    });
    if (n > worst.n) worst = { id, n };
  }
  if (worst.n) out.push(`n${worst.id} threw away ${worst.n} ${plural(worst.n, 'entry', 'entries')} that a newer leader did not have. None had been committed, so nobody had been told they were safe.`);

  const open = tl.ops.filter((o) => o.open).length;
  if (open) out.push(`${open} ${plural(open, 'request', 'requests')} never got an answer. No answer is honest; a wrong one would not be.`);

  if (!out.length) {
    out.push(s.faults.some((f) => f.kind === 'crash')
      ? 'A majority stayed in touch throughout, and what crashed came back with its term, vote and log from disk.'
      : 'A majority stayed in touch throughout, and that is all Raft needs.');
  }
  return out;
}

/** Something the visitor has not tried in this scenario. */
export function dare(s: Scenario): string {
  const has = (k: Fault['kind']) => s.faults.some((f) => f.kind === k);
  if (!has('partition') && !has('cut-link')) return 'Try this: cut the leader off with a partition, and keep the clients busy.';
  if (!has('crash')) return 'Try this: crash the new leader just after it is elected.';
  if (!has('pause')) return 'Try this: pause the leader long enough for another to take over, then let it wake up.';
  if (!has('clock-rate')) return 'Try this: make the leader’s clock run slow while it is cut off.';
  if (s.net.drop_ppm === 0) return 'Try this: lose a tenth of all messages (in the settings) on top of it.';
  return 'Try this: move the faults closer together, or let “Hunt anyway” throw thousands of random ones at it.';
}
