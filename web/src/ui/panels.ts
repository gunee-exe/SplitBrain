import { FAULT_NAMES, blankFault, faultLabel, type ToolKind } from '../model/scenario';
import { opText, ruleTitle } from '../model/story';
import type { NodeState, Timeline } from '../model/timeline';
import { fmtTime } from '../model/view';
import type { Fault, TraceEvent } from '../types';
import { h, termVar } from './dom';

const ms = (us: number) => fmtTime(Math.round(us));
const round = (us: number) => fmtTime(Math.round(us / 1000) * 1000);
export const TOOLS: ToolKind[] = ['crash', 'partition', 'cut-link', 'pause', 'clock-rate', 'slow'];

/** Every node's state at the playhead, with the logs aligned by index so that a difference is a visible step. */
export class ClusterPanel {
  private key = '';
  constructor(private readonly root: HTMLElement) {
    new ResizeObserver(() => { if (this.last) { this.key = ''; this.render(...this.last); } }).observe(root);
  }
  private last: [Timeline, number] | null = null;

  render(tl: Timeline, t: number) {
    this.last = [tl, t];
    const states = tl.stateAt(t);
    const width = this.root.clientWidth, narrow = width < 560;
    const key = JSON.stringify([width, tl.report.hash, states.map((s) => s && [s.t, s.term, s.role, s.up, s.commit, s.applied])]);
    if (key === this.key) return;
    this.key = key;

    const lastIndex = Math.max(1, ...states.map((s) => (s ? s.logStart + s.log.length - 1 : 0)));
    const room = Math.max(120, width - (narrow ? 150 : 118 + 58 * 4 + 24));
    const n = Math.max(3, Math.floor(room / (narrow ? 44 : 74)));
    const entry = (s: NodeState | null, i: number) => s?.log[i - s.logStart];
    const split = new Set(Array.from({ length: Math.min(lastIndex, 300) }, (_, k) => lastIndex - k).filter((i) =>
      new Set(states.filter((s) => s && s.commit >= i && entry(s, i)).map((s) => JSON.stringify(entry(s, i)))).size > 1));
    // Show the newest entries, unless the logs part ways earlier: then show where.
    const from = Math.max(1, Math.min(lastIndex - n + 1, Math.min(...split) - 1));
    const cols = Array.from({ length: Math.min(n, Math.max(lastIndex, 1)) }, (_, i) => from + i);
    const style = `grid-template-columns: repeat(${Math.max(cols.length, narrow ? 3 : 6)}, minmax(0, 1fr))`;

    const row = (id: number, s: NodeState | null) => {
      const role = !s ? 'not started' : s.up ? s.role : 'down';
      const glyph = role === 'leader' ? 'leader' : role.endsWith('candidate') ? 'cand' : role === 'follower' ? 'follower' : 'down';
      return h('tr', { 'data-culprit': tl.report.violation?.nodes.includes(id) },
        h('td', {}, `n${id}`),
        h('td', { class: 'role' }, h('div', { class: 'roleword', title: role }, h('i', { class: `k ${glyph}`, style: s?.up ? `--ink:${termVar(s.term)}` : '' }), h('span', {}, role))),
        h('td', {}, s ? String(s.term) : '–'),
        h('td', { class: 'vote' }, s?.vote ? `n${s.vote}` : '–'),
        h('td', {}, s ? (s.applied === s.commit ? String(s.commit) : `${s.commit} (${s.applied})`) : '–'),
        h('td', {}, h('div', { class: 'cells', style }, ...cols.map((i) => {
          const e = entry(s, i);
          if (!e) return s && i < s.logStart ? h('div', { class: 'snap', title: `index ${i} is in the snapshot` }, 'snap') : h('div');
          const done = i <= s!.commit;
          return h('div', {
            class: `${done ? 'done' : 'open'}${split.has(i) && done ? ' bad' : ''}`, style: `--tc:${termVar(e[0])}`,
            title: `index ${i}, term ${e[0]}: ${e[1]}${done ? ', committed' : ', not committed yet'}${split.has(i) && done ? ', but another node committed something else here' : ''}`,
          }, h('b', {}, `term ${e[0]}`), h('span', {}, e[1]));
        }))));
    };
    this.root.replaceChildren(h('table', {},
      h('thead', {}, h('tr', {},
        h('th', { class: 'meta', style: 'width:40px' }, 'node'), h('th', { class: 'role' }, narrow ? '' : 'role'), h('th', { class: 'meta' }, 'term'), h('th', { class: 'meta vote' }, 'voted'),
        h('th', { class: 'meta', title: 'committed (applied)' }, narrow ? 'comm.' : 'commit'),
        h('th', {}, h('div', { class: 'cells', style }, ...cols.map((i, k) => h('div', { class: 'idx' }, k === 0 ? `log ${i}` : String(i))))))),
      h('tbody', {}, ...tl.nodeIds.map((id, i) => row(id, states[i] ?? null)))));
  }
}

export interface FaultPanelEvents {
  select(i: number | null): void;
  edit(i: number, patch: Partial<Fault>): void;
  remove(i: number): void;
  add(f: Fault): void;
  now(): number;
}

/** The fault list as a form: everything the diagram's drags can do, for keyboards and exact values. */
export function renderFaults(root: HTMLElement, tl: Timeline, selected: number | null, on: FaultPanelEvents) {
  const s = tl.report.scenario, nodes = Array.from({ length: s.nodes }, (_, i) => i + 1);
  const number = (label: string, value: number, set: (v: number) => void, step = 1) => h('label', {}, label,
    h('input', { type: 'number', min: 0, step, value, onchange: (e) => { const v = Number((e.target as HTMLInputElement).value); if (Number.isFinite(v) && v >= 0) set(v); } }));
  const pick = (label: string, value: number, set: (v: number) => void) => {
    const el = h('select', { onchange: (e) => set(Number((e.target as HTMLSelectElement).value)) }, ...[...new Set([...nodes, value])].map((n) => h('option', { value: n, selected: n === value }, `n${n}`)));
    return h('label', {}, label, el);
  };
  const form = (f: Fault, i: number) => {
    const set = (p: Partial<Fault>) => on.edit(i, p);
    const own: Node[] = f.kind === 'partition'
      ? [h('fieldset', {}, h('legend', { class: 'sr' }, 'One side of the partition'), ...nodes.map((n) => h('label', {},
        h('input', {
          type: 'checkbox', checked: f.group.includes(n),
          onchange: () => {
            const group = f.group.includes(n) ? f.group.filter((x) => x !== n) : [...f.group, n].sort((a, b) => a - b);
            // An empty side or a full one would not be a partition.
            set(group.length && group.length < s.nodes ? { group } : {});
          },
        }), ` n${n}`)))]
      : f.kind === 'cut-link' ? [pick('From', f.from, (from) => { if (from !== f.to) set({ from }); else set({ from, to: f.from }); }), pick('To', f.to, (to) => { if (to !== f.from) set({ to }); else set({ to, from: f.to }); })]
        : [pick('Node', f.node, (node) => set({ node })),
          ...(f.kind === 'clock-rate' ? [number('Clock speed, ×', f.permille / 1000, (v) => set({ permille: Math.round(v * 1000) }), 0.1)] : []),
          ...(f.kind === 'slow' ? [number('Extra delay, ms', f.extra_us / 1000, (v) => set({ extra_us: Math.round(v * 1000) }))] : [])];
    return h('form', { onsubmit: (e) => e.preventDefault() }, ...own,
      number('Start, ms', f.at_us / 1000, (v) => set({ at_us: Math.round(v * 1000) })),
      number('Lasts, ms', f.dur_us / 1000, (v) => set({ dur_us: Math.round(v * 1000) })),
      h('button', { type: 'button', onclick: () => on.remove(i) }, 'Delete'));
  };
  const kind = h('select', { id: 'add-kind', 'aria-label': 'Kind of fault' }, ...TOOLS.map((k) => h('option', { value: k }, FAULT_NAMES[k])));
  const list = h('div', { class: 'fault-list' }, ...(s.faults.length ? s.faults.map((f, i) => h('div', { class: 'fault', 'data-on': i === selected },
    h('button', { type: 'button', 'aria-expanded': i === selected ? 'true' : 'false', onclick: () => on.select(i === selected ? null : i) },
      h('span', {}, faultLabel(f)), h('span', {}, `${round(f.at_us)}, for ${round(f.dur_us)}`)),
    i === selected ? form(f, i) : null)) : [h('p', { class: 'empty' }, 'No faults. The network and the machines behave.')]));
  const scroll = root.querySelector('.fault-list')?.scrollTop ?? 0;
  root.replaceChildren(list, h('div', { class: 'add' }, kind,
    h('button', { type: 'button', onclick: () => on.add(blankFault(kind.value as ToolKind, on.now(), s)) }, 'Add at playhead')));
  list.scrollTop = scroll;
  if (selected !== null) list.querySelector('[data-on]')?.scrollIntoView({ block: 'nearest' });
}

export function eventText(tl: Timeline, e: TraceEvent, names: Map<number, string>): string {
  switch (e.k) {
    case 'node': return e.up ? `n${e.n} is ${e.role} in term ${e.term}, commit ${e.commit}` : `n${e.n} is down`;
    case 'send': return `n${e.from} sends ${e.type.replace('-', ' ')} to n${e.to}${e.info ? `: ${e.info}` : ''}`;
    case 'recv': return `${names.get(e.id) ?? 'message'} arrives`;
    case 'drop': return `${names.get(e.id) ?? 'message'} is lost (${e.why})`;
    case 'fault': { const f = tl.report.scenario.faults[e.i]; return `${f ? faultLabel(f) : 'fault'} ${e.on ? 'starts' : 'ends'}`; }
    case 'invoke': return `c${e.client} asks n${e.to}, op ${e.op}`;
    case 'return': { const o = tl.ops.find((q) => q.id === e.op); return `op ${e.op} returns: ${o ? opText(o) : ''}`; }
    case 'violation': return `Broken: ${ruleTitle(e.rule)}`;
  }
}

/** A text view of the trace around the playhead; the diagram's equivalent for screen readers. */
export class EventList {
  private names = new Map<number, string>();
  private tl: Timeline | null = null;
  private key = '';
  constructor(private readonly root: HTMLElement, private readonly seek: (t: number) => void) {}
  render(tl: Timeline, t: number) {
    if (tl !== this.tl) { this.tl = tl; this.key = ''; this.names = new Map(tl.messages.map((m) => [m.id, `${m.type.replace('-', ' ')} n${m.from}→n${m.to}`])); }
    const { trace } = tl.report;
    let lo = 0, hi = trace.length;
    while (lo < hi) { const m = (lo + hi) >> 1; if (trace[m]!.t <= t) lo = m + 1; else hi = m; }
    const cur = lo - 1, from = Math.max(0, Math.min(cur - 5, trace.length - 12)), key = `${cur}`;
    if (key === this.key) return;
    this.key = key;
    this.root.replaceChildren(...trace.slice(from, from + 12).map((e, i) => h('button', {
      type: 'button', class: 'event', 'aria-current': from + i === cur ? 'true' : null, 'data-bad': e.k === 'violation', onclick: () => this.seek(e.t),
    }, h('span', {}, ms(e.t)), h('span', {}, eventText(tl, e, this.names)))));
  }
}
