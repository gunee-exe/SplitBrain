/** Pure geometry of the space-time diagram: time windows, ticks, culling, level of detail, lanes. */

export interface Window { t0: number; t1: number }

export const MIN_SPAN_US = 200;

export const tToX = (v: Window, width: number, t: number) => ((t - v.t0) / (v.t1 - v.t0)) * width;
export const xToT = (v: Window, width: number, x: number) => v.t0 + (x / width) * (v.t1 - v.t0);

const fit = (t0: number, span: number, b: Window): Window => {
  const s = Math.min(span, b.t1 - b.t0);
  const a = Math.min(Math.max(t0, b.t0), b.t1 - s);
  return { t0: a, t1: a + s };
};

export function zoomAt(v: Window, factor: number, anchor: number, bounds: Window): Window {
  const span = Math.max(MIN_SPAN_US, (v.t1 - v.t0) * factor);
  const at = (anchor - v.t0) / (v.t1 - v.t0);
  return fit(anchor - at * span, span, bounds);
}

export const pan = (v: Window, dt: number, bounds: Window) => fit(v.t0 + dt, v.t1 - v.t0, bounds);

export function ticks(v: Window, max: number): { step: number; major: number[] } {
  const raw = (v.t1 - v.t0) / Math.max(1, max);
  const mag = 10 ** Math.floor(Math.log10(Math.max(1, raw)));
  const step = [1, 2, 5, 10].map((m) => m * mag).find((s) => s >= raw) ?? 10 * mag;
  const major: number[] = [];
  for (let t = Math.ceil(v.t0 / step) * step; t <= v.t1; t += step) major.push(t);
  return { step, major };
}

/** Virtual µs as text; `step` limits the digits to what neighbouring ticks need. */
export function fmtTime(t: number, step = 1): string {
  if (t === 0) return '0';
  const [unit, div] = step >= 100_000 ? (['s', 1e6] as const) : (['ms', 1e3] as const);
  const digits = Math.max(0, Math.ceil(Math.log10(div / step) - 1e-9));
  return `${(t / div).toFixed(digits).replace(/(\.\d*?)0+$/, '$1').replace(/\.$/, '')} ${unit}`;
}

const BLOCK = 128;

/** Finds intervals overlapping a window. Items are sorted by start; a few may be very long. */
export class BlockIndex {
  /** Items looked at by the last query, for tests and profiling. */
  lastScanned = 0;
  private readonly maxEnd: Float64Array;
  constructor(private readonly starts: Float64Array, private readonly ends: Float64Array) {
    this.maxEnd = new Float64Array(Math.ceil(starts.length / BLOCK)).fill(-Infinity);
    for (let i = 0; i < ends.length; i++) {
      const b = (i / BLOCK) | 0;
      if (ends[i]! > this.maxEnd[b]!) this.maxEnd[b] = ends[i]!;
    }
  }
  /** How many items start within the window. */
  startsWithin(t0: number, t1: number): number {
    const below = (t: number, orAt: boolean) => {
      let lo = 0, hi = this.starts.length;
      while (lo < hi) { const m = (lo + hi) >> 1, s = this.starts[m]!; if (s < t || (orAt && s === t)) lo = m + 1; else hi = m; }
      return lo;
    };
    return below(t1, true) - below(t0, false);
  }
  query(t0: number, t1: number, visit: (i: number) => void): void {
    this.lastScanned = 0;
    for (let b = 0; b < this.maxEnd.length; b++) {
      if (this.starts[b * BLOCK]! > t1) return;
      if (this.maxEnd[b]! < t0) continue;
      const end = Math.min(this.starts.length, (b + 1) * BLOCK);
      for (let i = b * BLOCK; i < end; i++) {
        this.lastScanned++;
        if (this.starts[i]! > t1) return;
        if (this.ends[i]! >= t0) visit(i);
      }
    }
  }
}

/** Drops marks that would land on the same pixels as one already drawn. */
export class PixelThinner {
  private readonly seen = new Set<number>();
  /** `column` is how many pixels count as one place. */
  constructor(private readonly width: number, private readonly column = 1) {}
  reset() { this.seen.clear(); }
  /** `pair` < 4096 identifies the two lanes and the style. */
  take(pair: number, x0: number, x1: number): boolean {
    const clampX = (x: number) => Math.round(Math.min(Math.max(x, -this.width), 2 * this.width) / this.column) + this.width;
    const w = 3 * this.width + 2;
    const key = (clampX(x0) * w + clampX(x1)) * 4096 + pair;
    if (this.seen.has(key)) return false;
    this.seen.add(key);
    return true;
  }
}

export interface Lane { kind: 'client' | 'node'; id: number; y: number; h: number }
export interface Layout {
  lanes: Lane[];
  height: number;
  nodeY(id: number): number;
  clientY(id: number): number;
  laneAt(y: number): Lane;
}

export function laneLayout(clients: number[], nodes: number[], height: number): Layout {
  const ch = clients.length ? Math.min(24, (height * 0.32) / clients.length) : 0;
  const nh = (height - ch * clients.length) / Math.max(1, nodes.length);
  const lanes: Lane[] = [];
  let top = 0;
  for (const id of clients) { lanes.push({ kind: 'client', id, y: top + ch / 2, h: ch }); top += ch; }
  for (const id of nodes) { lanes.push({ kind: 'node', id, y: top + nh / 2, h: nh }); top += nh; }
  const y = (kind: Lane['kind']) => {
    const m = new Map(lanes.filter((l) => l.kind === kind).map((l) => [l.id, l.y]));
    return (id: number) => m.get(id) ?? 0;
  };
  return {
    lanes, height, nodeY: y('node'), clientY: y('client'),
    laneAt: (at) => lanes.find((l) => at < l.y + l.h / 2) ?? lanes.at(-1)!,
  };
}

export function segmentDistance(px: number, py: number, x0: number, y0: number, x1: number, y1: number): number {
  const dx = x1 - x0, dy = y1 - y0;
  const len = dx * dx + dy * dy;
  const u = len === 0 ? 0 : Math.min(1, Math.max(0, ((px - x0) * dx + (py - y0) * dy) / len));
  return Math.hypot(px - x0 - u * dx, py - y0 - u * dy);
}
