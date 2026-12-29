/**
 * MOCK. Not the engine: a toy, scripted imitation of a Raft cluster that produces plausible traces,
 * so the interface can be developed and tested without the WebAssembly build. It is reachable only
 * through `?mock`, which shows a banner. All it models: elections, replication, faults and two bugs: stale reads, and
 * a quorum that is one short, which stands in for every bug that is not about reads.
 */
import { MIN_FAULT_US, faultLabel, faultNodes, removeFault, updateFault, withNodes } from '../model/scenario';
import { BUG_STORIES } from '../model/story';
import type { Beat, BugInfo, Fault, HistoryOp, HuntResult, LogEntry, NodeDelta, Report, Role, Scenario, ShrinkProgress, Story, TraceEvent, Weight } from '../types';
import type { EngineCore } from './core';

/** Every random choice hashes its identity, so removing one fault leaves the rest of the run alone. */
function hash(...xs: (number | string)[]): number {
  let h = 2166136261;
  for (const x of xs) for (const c of `${x}|`) h = Math.imul(h ^ c.charCodeAt(0), 16777619);
  h ^= h >>> 15; h = Math.imul(h, 0x2c1b3c6d); h ^= h >>> 12; h = Math.imul(h, 0x297a2d39); h ^= h >>> 15;
  return (h >>> 0) / 4294967296;
}
const between = (lo: number, hi: number, u: number) => Math.floor(lo + (hi - lo) * u);

const READ_BUGS = ['stale-read', 'lease-read', 'read-before-noop'];

interface Entry { term: number; label: string; op: number | null }
interface Node {
  id: number; up: boolean; paused: boolean; role: Role; term: number; vote: number | null; log: Entry[]; commit: number;
  votes: Set<number>; match: Map<number, number>; deadline: number; timer: number; shown: string; shownLog: Entry[];
}

class Toy {
  readonly trace: TraceEvent[] = [];
  readonly history: HistoryOp[] = [];
  private readonly queue: { t: number; n: number; f: () => void }[] = [];
  private readonly nodes: Node[];
  private readonly active = new Set<Fault>();
  private readonly links = new Map<string, number>();
  private readonly retries = new Map<number, () => void>();
  private now = 0;
  private order = 0;
  private msgs = 0;
  private dropped = 0;
  private elections = 0;
  private crashes = 0;
  private broken: Report['violation'] = null;
  private readonly leaders = new Map<number, number>();

  constructor(private readonly s: Scenario) {
    this.nodes = Array.from({ length: s.nodes }, (_, i) => ({
      id: i + 1, up: true, paused: false, role: 'follower' as Role, term: 0, vote: null, log: [], commit: 0,
      votes: new Set<number>(), match: new Map<number, number>(), deadline: 0, timer: 0, shown: '', shownLog: [],
    }));
  }

  private at(dt: number, f: () => void) {
    const e = { t: this.now + Math.max(1, Math.round(dt)), n: this.order++, f };
    let i = this.queue.length;
    while (i > 0 && (this.queue[i - 1]!.t < e.t || (this.queue[i - 1]!.t === e.t && this.queue[i - 1]!.n < e.n))) i--;
    this.queue.splice(i, 0, e); // sorted latest first, so the next event is popped off the end
  }

  private get quorum() { return Math.floor(this.s.nodes / 2) + (this.s.bugs.some((b) => !READ_BUGS.includes(b)) ? 0 : 1); }

  private show(n: Node) {
    const { up, role, term, vote, commit } = n;
    const key = JSON.stringify([up, role, term, vote, commit]);
    let same = 0;
    while (same < n.log.length && n.shownLog[same] === n.log[same]) same++;
    const logChanged = same < n.log.length || n.log.length !== n.shownLog.length;
    if (key === n.shown && !logChanged) return;
    const d: NodeDelta = { t: this.now, k: 'node', n: n.id, up, role, term, vote, commit, applied: commit, snap: 0, voters: this.nodes.map((x) => x.id) };
    if (logChanged) d.log = { from: same + 1, entries: n.log.slice(same).map((e): LogEntry => [e.term, e.label]) };
    this.trace.push(d);
    n.shown = key;
    n.shownLog = [...n.log];
  }

  private cut(a: number, b: number) {
    for (const f of this.active) {
      if (f.kind === 'partition' && f.group.includes(a) !== f.group.includes(b)) return true;
      if (f.kind === 'cut-link' && f.from === a && f.to === b) return true;
    }
    return false;
  }

  private send(from: Node, to: Node, type: string, info: string, deliver: () => void) {
    const link = `${from.id}>${to.id}`, k = (this.links.get(link) ?? 0) + 1;
    this.links.set(link, k);
    const id = ++this.msgs, { net, seed } = this.s;
    let delay = between(net.min_us, net.max_us, hash(seed, 'lat', link, k));
    for (const f of this.active) if (f.kind === 'slow' && (f.node === from.id || f.node === to.id)) delay += f.extra_us;
    const lost = hash(seed, 'loss', link, k) * 1e6 < net.drop_ppm ? 'loss' : this.cut(from.id, to.id) ? 'partition' : null;
    this.trace.push({ t: this.now, k: 'send', id, from: from.id, to: to.id, type, term: from.term, info, arrive: lost ? null : this.now + delay });
    if (lost) { this.dropped++; this.trace.push({ t: this.now, k: 'drop', id, why: lost }); return; }
    this.at(delay, () => {
      if (!to.up || to.paused) { this.dropped++; this.trace.push({ t: this.now, k: 'drop', id, why: to.up ? 'paused' : 'down' }); return; }
      this.trace.push({ t: this.now, k: 'recv', id });
      deliver();
      this.show(to);
    });
  }

  private arm(n: Node) {
    const k = ++n.timer;
    const rate = [...this.active].find((f) => f.kind === 'clock-rate' && f.node === n.id);
    const wait = between(150_000, 300_000, hash(this.s.seed, 'timeout', n.id, n.term, k)) * (rate?.kind === 'clock-rate' ? 1000 / Math.max(1, rate.permille) : 1);
    this.at(wait, () => { if (n.timer === k && n.up && n.role !== 'leader') { if (n.paused) this.arm(n); else this.campaign(n); } });
  }

  private others(n: Node) { return this.nodes.filter((x) => x !== n); }
  private step(n: Node, term: number) { if (term > n.term) { n.term = term; n.vote = null; n.role = 'follower'; this.arm(n); } }

  private campaign(n: Node) {
    n.term++; n.role = 'candidate'; n.vote = n.id; n.votes = new Set([n.id]);
    this.show(n);
    this.arm(n);
    const { term } = n, len = n.log.length, last = n.log.at(-1)?.term ?? 0;
    for (const o of this.others(n)) {
      this.send(n, o, 'vote', `asks for a vote in term ${term}, last entry ${len}@${last}`, () => {
        this.step(o, term);
        const mine = o.log.at(-1)?.term ?? 0;
        const ok = term === o.term && (o.vote === null || o.vote === n.id) && (last > mine || (last === mine && len >= o.log.length));
        if (ok) { o.vote = n.id; this.arm(o); }
        this.show(o);
        this.send(o, n, 'vote-reply', ok ? 'granted' : 'refused', () => {
          this.step(n, o.term);
          if (ok && n.role === 'candidate' && n.term === term) { n.votes.add(o.id); this.win(n); }
        });
      });
    }
    this.win(n);
  }

  private win(n: Node) {
    if (n.votes.size < this.quorum) return;
    n.role = 'leader';
    this.elections++;
    n.match = new Map();
    n.log = [...n.log, { term: n.term, label: 'noop', op: null }];
    this.show(n);
    const rival = this.leaders.get(n.term);
    if (rival !== undefined && rival !== n.id) {
      this.fail({ rule: 'election-safety', t: this.now, detail: `n${rival} and n${n.id} both won term ${n.term}`, nodes: [rival, n.id], ops: [] });
    }
    this.leaders.set(n.term, n.id);
    this.beat(n, n.term);
  }

  private fail(v: NonNullable<Report['violation']>) {
    if (this.broken) return;
    this.broken = v;
    this.trace.push({ t: this.now, k: 'violation', rule: v.rule });
  }

  private beat(n: Node, term: number) {
    if (!n.up || n.role !== 'leader' || n.term !== term) return;
    if (!n.paused) for (const o of this.others(n)) this.replicate(n, o);
    this.at(50_000, () => this.beat(n, term));
  }

  private replicate(n: Node, o: Node) {
    const { term, commit } = n, log = n.log, extra = log.length - (n.match.get(o.id) ?? 0);
    this.send(n, o, 'append', extra ? `${extra} entr${extra === 1 ? 'y' : 'ies'}, commit ${commit}` : `heartbeat, commit ${commit}`, () => {
      this.step(o, term);
      const ok = term === o.term && log.length >= o.commit;
      if (ok) {
        if (o.role !== 'follower') o.role = 'follower';
        this.arm(o);
        if (log.some((e, i) => o.log[i] !== e)) o.log = [...log];
        o.commit = Math.max(o.commit, Math.min(commit, log.length));
        this.show(o);
      }
      this.send(o, n, 'append-reply', ok ? `matches up to ${log.length}` : 'rejected', () => {
        this.step(n, o.term);
        if (!ok || n.role !== 'leader' || n.term !== term) return;
        n.match.set(o.id, Math.max(n.match.get(o.id) ?? 0, log.length));
        this.advance(n);
      });
    });
  }

  private advance(n: Node) {
    for (let i = n.log.length; i > n.commit; i--) {
      const copies = 1 + [...n.match.values()].filter((m) => m >= i).length;
      if (copies < this.quorum || n.log[i - 1]!.term !== n.term) continue;
      const fresh = n.log.slice(n.commit, i);
      n.commit = i;
      this.show(n);
      for (const e of fresh) if (e.op !== null) this.reply(e.op, this.valueAt(n, i, e));
      return;
    }
  }

  /** The value of the op's key after applying the log up to its entry; `upTo` bounds direct reads. */
  private valueAt(n: Node, upTo: number, until?: Entry, key?: string): string {
    const k = key ?? this.history[(until?.op ?? 1) - 1]!.key;
    const done = new Set<number>();
    let v = '';
    for (const e of n.log.slice(0, upTo)) {
      if (e.op !== null && !done.has(e.op)) {
        done.add(e.op);
        const h = this.history[e.op - 1]!;
        if (h.op === 'append' && h.key === k) v += h.arg ?? '';
      }
      if (e === until) break;
    }
    return v;
  }

  private reply(op: number, value: string) {
    const h = this.history[op - 1]!;
    if (h.done !== null) return;
    this.at(between(500, 1500, hash(this.s.seed, 'reply', op)), () => {
      if (h.done !== null) return;
      h.done = this.now;
      h.ret = h.op === 'get' ? { value: value || null } : 'done';
      this.trace.push({ t: this.now, k: 'return', op });
      this.retries.get(op)?.();
    });
  }

  private client(c: number, k: number, hint: number) {
    const { seed, ops_per_client, keys, horizon_ms } = this.s;
    if (k >= ops_per_client || this.now > horizon_ms * 1000) return;
    const id = this.history.length + 1, key = `k${between(0, keys, hash(seed, 'key', c, k))}`, read = hash(seed, 'op', c, k) < 0.5;
    this.history.push({ id, client: c, op: read ? 'get' : 'append', key, arg: read ? null : `c${c}.${k};`, expect: null, call: this.now, done: null, ret: null });
    let target = hint;
    this.retries.set(id, () => this.at(between(5_000, 60_000, hash(seed, 'think', c, k)), () => this.client(c, k + 1, target)));
    const attempt = (n: number) => {
      if (this.history[id - 1]!.done !== null || this.now > (horizon_ms + 400) * 1000) return;
      this.trace.push({ t: this.now, k: 'invoke', op: id, client: c, to: target });
      const node = this.nodes[target - 1]!;
      let wait = 20_000;
      if (node.up && !node.paused && node.role === 'leader') {
        wait = 250_000;
        if (read && this.s.bugs.some((b) => READ_BUGS.includes(b))) this.reply(id, this.valueAt(node, node.commit, undefined, key));
        else {
          node.log = [...node.log, { term: node.term, label: read ? `get ${key}` : `${key}+=c${c}.${k}`, op: id }];
          this.show(node);
          for (const o of this.others(node)) this.replicate(node, o);
          this.advance(node);
        }
      }
      this.at(wait, () => {
        if (this.history[id - 1]!.done !== null) return;
        target = (target % this.s.nodes) + 1;
        attempt(n + 1);
      });
    };
    attempt(0);
  }

  private toggle(f: Fault, i: number, on: boolean) {
    this.trace.push({ t: this.now, k: 'fault', i, on });
    if (on) this.active.add(f); else this.active.delete(f);
    if (f.kind !== 'crash' && f.kind !== 'pause') return;
    const n = this.nodes[f.node - 1];
    if (!n) return;
    if (f.kind === 'pause') { n.paused = on; if (!on && n.role === 'leader') this.beat(n, n.term); return; }
    n.up = !on;
    n.role = 'follower';
    if (on) { this.crashes++; n.commit = 0; } else this.arm(n);
    this.show(n);
  }

  run(): Report {
    const { s } = this, end = (s.horizon_ms + 500) * 1000;
    for (const n of this.nodes) { this.show(n); this.arm(n); }
    s.faults.forEach((f, i) => {
      if (f.at_us > s.horizon_ms * 1000) return;
      this.at(f.at_us, () => this.toggle(f, i, true));
      this.at(Math.min(f.at_us + f.dur_us, s.horizon_ms * 1000 + 1), () => this.toggle(f, i, false));
    });
    for (let c = 1; c <= s.clients; c++) this.at(between(1000, 80_000, hash(s.seed, 'start', c)), () => this.client(c, 0, 1 + ((c - 1) % s.nodes)));
    for (let e = this.queue.pop(); e && e.t <= end && !this.broken; e = this.queue.pop()) { this.now = e.t; e.f(); }
    if (!this.broken) this.checkReads();
    const done = this.history.filter((h) => h.done !== null).length;
    return {
      scenario: s, hash: Math.floor(hash(JSON.stringify(this.trace)) * 2 ** 32).toString(16).padStart(16, '0'), violation: this.broken,
      history: this.history, trace: this.trace,
      stats: { events: this.trace.length, messages: this.msgs, dropped: this.dropped, elections: this.elections, crashes: this.crashes, fsyncs: 0, ops_ok: done, ops_total: this.history.length, end_us: this.now },
    };
  }

  /** Only catches one shape: a read that misses a write acknowledged before the read began. */
  private checkReads() {
    for (const r of this.history) {
      if (r.op !== 'get' || r.done === null || r.ret === null || typeof r.ret !== 'object' || !('value' in r.ret)) continue;
      const got = r.ret.value ?? '';
      const missed = this.history.find((w) => w.op === 'append' && w.key === r.key && w.done !== null && w.done < r.call && !got.includes(w.arg ?? ''));
      if (!missed) continue;
      this.fail({ rule: 'linearizability', t: this.now, detail: `op ${r.id} read ${r.key} without “${missed.arg}”, which op ${missed.id} had already been told was stored`, nodes: [], ops: [missed.id, r.id] });
      return;
    }
  }
}

function* smaller(s: Scenario): Generator<Scenario> {
  for (let i = s.faults.length - 1; i >= 0; i--) yield removeFault(s, i);
  if (s.ops_per_client > 1) yield { ...s, ops_per_client: Math.ceil(s.ops_per_client / 2) };
  if (s.ops_per_client > 1) yield { ...s, ops_per_client: s.ops_per_client - 1 };
  if (s.clients > 1) yield { ...s, clients: s.clients - 1 };
  if (s.nodes > 3) yield withNodes(s, s.nodes - 1);
  if (s.horizon_ms > 300) yield { ...s, horizon_ms: Math.ceil(s.horizon_ms * 0.8) };
  if (s.net.drop_ppm > 0) yield { ...s, net: { ...s.net, drop_ppm: 0 } };
  for (let i = 0; i < s.faults.length; i++) {
    const d = s.faults[i]!.dur_us;
    if (d > 50 * MIN_FAULT_US) yield updateFault(s, i, { dur_us: Math.round(d * 0.7) }).scenario;
  }
}

export class MockCore implements EngineCore {
  private job: { best: Scenario; rule: string; tries: Generator<Scenario>; runs: number } | null = null;

  bugs(): BugInfo[] { return Object.entries(BUG_STORIES).map(([name, b]) => ({ name, describe: b.wrong })); }

  generate(seed: string, bugs: string[]): Scenario {
    const u = (k: string, i = 0) => hash(seed, 'gen', k, i);
    const nodes = u('n') < 0.5 ? 3 : 5, horizon_ms = between(2000, 5000, u('h'));
    const faults: Fault[] = [];
    for (let i = 0; i < between(4, 16, u('f')); i++) {
      const node = between(1, nodes + 1, u('node', i)), base = { at_us: between(100_000, horizon_ms * 900, u('at', i)), dur_us: between(40_000, 700_000, u('dur', i)) };
      const k = u('kind', i);
      if (k < 0.35) faults.push({ ...base, kind: 'partition', group: nodes === 5 && u('g', i) < 0.6 ? [node, (node % nodes) + 1].sort() : [node] });
      else if (k < 0.55) faults.push({ ...base, kind: 'crash', node });
      else if (k < 0.7) faults.push({ ...base, kind: 'pause', node });
      else if (k < 0.8) faults.push({ ...base, kind: 'slow', node, extra_us: between(5_000, 80_000, u('x', i)) });
      else if (k < 0.9) faults.push({ ...base, kind: 'clock-rate', node, permille: between(300, 2500, u('x', i)) });
      else faults.push({ ...base, kind: 'cut-link', from: node, to: (node % nodes) + 1 });
    }
    faults.sort((a, b) => a.at_us - b.at_us);
    return {
      seed, nodes, clients: between(2, 5, u('c')), ops_per_client: between(10, 30, u('o')), keys: between(1, 4, u('k')), horizon_ms,
      net: { min_us: 1000, max_us: between(3000, 20_000, u('l')), drop_ppm: u('d') < 0.5 ? 0 : between(0, 60_000, u('dp')), dup_ppm: 0 },
      disk: { min_us: 100, max_us: 2000 }, snapshot_every: 0, bugs, faults,
    };
  }

  run(s: Scenario): Report { return new Toy(s).run(); }

  account(s: Scenario): Story {
    const r = this.run(s), beats: Beat[] = [], roles = new Map<number, Role>();
    for (const e of r.trace) {
      const add = (text: string, kind: string, weight: Weight, nodes: number[], op: number | null = null) => beats.push({ t: e.t, text, kind, weight, nodes, op });
      if (e.k === 'fault') { const f = s.faults[e.i]!; add(`${faultLabel(f)} ${e.on ? 'starts' : 'ends'}`, e.on ? 'fault' : 'heal', e.on ? 'turn' : 'note', faultNodes(f)); }
      if (e.k === 'node') {
        if (e.role === 'leader' && roles.get(e.n) !== 'leader') add(`n${e.n} becomes leader of term ${e.term}`, 'leader', 'turn', [e.n]);
        roles.set(e.n, e.role);
      }
      if (e.k === 'violation') add(`${e.rule} violated`, 'violation', 'broken', r.violation?.nodes ?? []);
    }
    return { setting: `${s.nodes} nodes, mock`, beats };
  }

  hunt(bugs: string[], from: string, count: number): HuntResult {
    for (let i = 0; i < count; i++) {
      const s = this.generate(String(BigInt(from) + BigInt(i)), bugs), v = this.run(s).violation;
      if (v) return { tried: i + 1, found: s, rule: v.rule };
    }
    return { tried: count, found: null, rule: null };
  }

  shrinkStart(s: Scenario) {
    const v = this.run(s).violation;
    if (!v) throw new Error('nothing to shrink: this scenario does not fail');
    this.job = { best: s, rule: v.rule, tries: smaller(s), runs: 0 };
  }

  shrinkStep(budget: number): ShrinkProgress {
    const j = this.job;
    if (!j) throw new Error('no shrink in progress');
    for (let i = 0; i < budget; i++) {
      const next = j.tries.next();
      if (next.done) return { done: true, scenario: j.best, runs: j.runs };
      j.runs++;
      if (this.run(next.value).violation?.rule === j.rule) { j.best = next.value; j.tries = smaller(next.value); }
    }
    return { done: false, scenario: j.best, runs: j.runs };
  }
}
