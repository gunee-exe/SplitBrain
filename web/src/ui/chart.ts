import { faultLabel, faultNodes, blankFault, type ToolKind } from '../model/scenario';
import { opText, ruleTitle } from '../model/story';
import type { Msg, OpSpan, Timeline } from '../model/timeline';
import { PixelThinner, fmtTime, laneLayout, pan, segmentDistance, tToX, ticks, xToT, zoomAt, type Layout, type Window } from '../model/view';
import type { Fault, Scenario } from '../types';
import { FONT, h, prepare, reducedMotion, termColour, type Palette } from './dom';

export type Selection = { kind: 'msg' | 'op'; id: number } | { kind: 'fault'; id: number } | null;

export interface ChartEvents {
  onWindow(v: Window): void;
  onSeek(t: number): void;
  onSelect(s: Selection): void;
  onDrawFault(f: Fault): void;
  onEditFault(i: number, patch: Partial<Fault>): void;
}

type Handle = { kind: 'fault'; id: number } | { kind: 'edge'; id: number; side: 0 | 1 };
type Hit = { kind: 'msg' | 'op' | 'node'; id: number } | Handle | null;

const TOP = 24, BOTTOM = 24, GUTTER = 38, RIGHT = 18;
const font = (px: number, weight = 400) => `${weight} ${px}px ${FONT}`;

/**
 * The space-time diagram. The base canvas holds everything that depends on the run and the window;
 * the overlay holds the playhead, messages in flight, hover and drags, so playing is cheap.
 */
export class SpaceTime {
  private tl: Timeline | null = null;
  private layout: Layout = laneLayout([], [], 1);
  private pal!: Palette;
  private w = 1;
  private hgt = 1;
  private time = 0;
  private hover: Hit = null;
  private hoverAt: { x: number; y: number } | null = null;
  private selection: Selection = null;
  private tool: ToolKind | null = null;
  private dirtyBase = true;
  private frame = 0;
  private anim = 0;
  private pointers = new Map<number, { x: number; y: number }>();
  private drag: { mode: 'pan' | 'draw' | 'edit' | 'scrub'; x: number; y: number; moved: boolean; v: Window; hit: Hit; pinch: number } | null = null;
  private ghost: Fault | null = null;
  private labels: { x: number; w: number }[] = [];
  private mark: { t: number; nodes: number[] } | null = null;
  view: Window = { t0: 0, t1: 1 };
  /** Milliseconds the last full redraw took. */
  lastDraw = 0;

  constructor(private readonly base: HTMLCanvasElement, private readonly over: HTMLCanvasElement, private readonly tip: HTMLElement, private readonly on: ChartEvents) {
    new ResizeObserver(() => this.redraw()).observe(over);
    over.addEventListener('pointerdown', (e) => this.down(e));
    over.addEventListener('pointermove', (e) => this.move(e));
    over.addEventListener('pointerup', (e) => this.up(e));
    over.addEventListener('pointercancel', (e) => { this.pointers.delete(e.pointerId); this.drag = null; this.ghost = null; this.paint(); });
    over.addEventListener('pointerleave', () => { this.hover = null; this.hoverAt = null; this.paint(); });
    over.addEventListener('wheel', (e) => this.wheel(e), { passive: false });
  }

  setPalette(p: Palette) { this.pal = p; this.redraw(); }
  setTimeline(tl: Timeline, v?: Window) {
    this.tl = tl;
    this.hover = null;
    this.view = v ?? { t0: Math.min(this.view.t0, tl.end - 1), t1: Math.min(this.view.t1, tl.end) };
    this.redraw();
  }
  setTime(t: number) { this.time = t; this.paint(); }
  setSelection(s: Selection) { this.selection = s; this.redraw(); }
  /** Rings the nodes a line of the story is about. */
  setMark(m: { t: number; nodes: number[] } | null) { this.mark = m; this.paint(); }
  setTool(t: ToolKind | null) { this.tool = t; this.cursor(); }
  setView(v: Window, animate = false) {
    cancelAnimationFrame(this.anim);
    if (!animate || reducedMotion()) { this.view = v; this.changed(); return; }
    const from = this.view, start = performance.now();
    const step = (now: number) => {
      const u = Math.min(1, (now - start) / 550), e = 1 - (1 - u) ** 3;
      this.view = { t0: from.t0 + (v.t0 - from.t0) * e, t1: from.t1 + (v.t1 - from.t1) * e };
      this.changed();
      if (u < 1) this.anim = requestAnimationFrame(step);
    };
    this.anim = requestAnimationFrame(step);
  }
  zoom(factor: number, anchor = this.time >= this.view.t0 && this.time <= this.view.t1 ? this.time : (this.view.t0 + this.view.t1) / 2) {
    this.setView(zoomAt(this.view, factor, anchor, this.bounds()));
  }
  redraw() { this.dirtyBase = true; this.paint(); }

  private bounds(): Window { return { t0: 0, t1: this.tl?.end ?? 1 }; }
  private changed() { this.redraw(); this.on.onWindow(this.view); }
  private paint() {
    if (this.frame || !this.tl) return;
    this.frame = requestAnimationFrame(() => {
      this.frame = 0;
      if (!this.tl) return;
      if (this.dirtyBase) { this.dirtyBase = false; const t = performance.now(); this.drawBase(this.tl); this.lastDraw = performance.now() - t; }
      this.drawOver(this.tl);
    });
  }

  /** Width of the time axis; the margin keeps marks at the very end of a run in view. */
  private get plot() { return Math.max(1, this.w - GUTTER - RIGHT); }
  private x(t: number) { return GUTTER + tToX(this.view, this.plot, t); }
  private t(x: number) { return xToT(this.view, this.plot, x - GUTTER); }
  private nodeY(n: number) { return TOP + this.layout.nodeY(n); }

  // ---- drawing ------------------------------------------------------------------------------

  private drawBase(tl: Timeline) {
    const { ctx, w, h: hh } = prepare(this.base);
    this.w = w; this.hgt = hh;
    this.layout = laneLayout(tl.clientIds, tl.nodeIds, hh - TOP - BOTTOM);
    const p = this.pal, { t0, t1 } = this.view;
    ctx.fillStyle = p.sheet;
    ctx.fillRect(0, 0, w, hh);

    // Graph paper: four minor lines between labelled ones.
    const { step, major } = ticks(this.view, Math.max(3, this.plot / 110));
    ctx.lineWidth = 1;
    ctx.strokeStyle = p.grid;
    ctx.beginPath();
    for (let t = Math.ceil(t0 / (step / 5)) * (step / 5); t <= t1; t += step / 5) { const x = Math.round(this.x(t)) + 0.5; ctx.moveTo(x, TOP); ctx.lineTo(x, hh - BOTTOM); }
    ctx.stroke();
    ctx.strokeStyle = p.gridMajor;
    ctx.beginPath();
    for (const t of major) { const x = Math.round(this.x(t)) + 0.5; ctx.moveTo(x, TOP - 4); ctx.lineTo(x, hh - BOTTOM); }
    ctx.stroke();
    ctx.fillStyle = p.soft;
    ctx.font = font(13);
    ctx.textBaseline = 'middle';
    this.labels = [];
    for (const t of major) {
      const s = fmtTime(t, step), tw = ctx.measureText(s).width, x = Math.max(GUTTER, this.x(t) - tw / 2);
      if (x + tw < w - 4) { ctx.fillText(s, x, 11); this.labels.push({ x, w: tw }); }
    }

    ctx.save();
    ctx.beginPath();
    ctx.rect(GUTTER, 0, w - GUTTER, hh);
    ctx.clip();
    this.drawFaults(ctx, tl);
    this.drawMessages(ctx, tl);
    this.drawNodes(ctx, tl);
    this.drawOps(ctx, tl);
    this.drawFaultLabels(ctx, tl);
    this.drawMoment(ctx, tl);
    ctx.restore();

    ctx.font = font(15, 600);
    for (const l of this.layout.lanes) {
      const bad = l.kind === 'node' ? tl.report.violation?.nodes.includes(l.id) : false;
      ctx.fillStyle = bad ? p.alarm : l.kind === 'node' ? p.ink : p.soft;
      ctx.font = l.kind === 'node' ? font(16, 600) : font(13);
      ctx.fillText(`${l.kind === 'node' ? 'n' : 'c'}${l.id}`, 10, TOP + l.y);
    }
  }

  private visible(t0: number, t1: number) { return t1 >= this.view.t0 && t0 <= this.view.t1; }

  private faultRects(f: Fault, t0: number, t1: number) {
    const x0 = this.x(t0), x1 = Math.max(x0 + 3, this.x(t1));
    return faultNodes(f).flatMap((n) => {
      const l = this.layout.lanes.find((q) => q.kind === 'node' && q.id === n);
      return l ? [{ x: x0, w: x1 - x0, y: TOP + l.y - l.h / 2 + 2, h: l.h - 4 }] : [];
    });
  }

  private paintFault(ctx: CanvasRenderingContext2D, f: Fault, t0: number, t1: number, strong: boolean) {
    const p = this.pal, rects = this.faultRects(f, t0, t1);
    ctx.save();
    ctx.strokeStyle = ctx.fillStyle = p.ink;
    for (const r of rects) {
      ctx.globalAlpha = strong ? 0.16 : 0.075;
      ctx.fillRect(r.x, r.y, r.w, r.h);
      ctx.save();
      ctx.beginPath(); ctx.rect(r.x, r.y, r.w, r.h); ctx.clip();
      ctx.globalAlpha = strong ? 0.5 : 0.28;
      ctx.lineWidth = 1;
      const a = Math.max(r.x, 0), b = Math.min(r.x + r.w, this.w);
      ctx.beginPath();
      // One texture per kind, so that faults differ without relying on colour.
      if (f.kind === 'crash' || f.kind === 'remove-node') for (let x = a - (a % 7) - r.h; x < b; x += 7) { ctx.moveTo(x, r.y + r.h); ctx.lineTo(x + r.h, r.y); }
      else if (f.kind === 'pause') for (let x = a - (a % 6); x < b; x += 6) { ctx.moveTo(x + 0.5, r.y); ctx.lineTo(x + 0.5, r.y + r.h); }
      else if (f.kind === 'slow' || f.kind === 'clock-rate') for (let y = r.y + 3; y < r.y + r.h; y += 6) { ctx.moveTo(a, y + 0.5); ctx.lineTo(b, y + 0.5); }
      ctx.stroke();
      ctx.restore();
      ctx.globalAlpha = strong ? 1 : 0.45;
      ctx.lineWidth = strong ? 2 : 1;
      ctx.beginPath(); ctx.moveTo(r.x, r.y); ctx.lineTo(r.x, r.y + r.h); ctx.moveTo(r.x + r.w, r.y); ctx.lineTo(r.x + r.w, r.y + r.h); ctx.stroke();
    }
    // A partition is a wall: draw it wherever neighbouring lanes are on different sides.
    if (f.kind === 'partition' && rects[0]) {
      const lanes = this.layout.lanes.filter((l) => l.kind === 'node');
      ctx.globalAlpha = strong ? 1 : 0.75;
      ctx.lineWidth = 2;
      ctx.setLineDash([7, 4]);
      ctx.beginPath();
      lanes.forEach((l, i) => {
        const next = lanes[i + 1];
        if (!next || f.group.includes(l.id) === f.group.includes(next.id)) return;
        const y = TOP + l.y + l.h / 2;
        ctx.moveTo(rects[0]!.x, y); ctx.lineTo(rects[0]!.x + rects[0]!.w, y);
      });
      ctx.stroke();
    }
    ctx.restore();
  }

  private drawFaults(ctx: CanvasRenderingContext2D, tl: Timeline) {
    for (const s of tl.faults) {
      const f = tl.report.scenario.faults[s.i];
      if (f && this.visible(s.t0, s.t1)) this.paintFault(ctx, f, s.t0, s.t1, this.selection?.kind === 'fault' && this.selection.id === s.i);
    }
  }

  /** Labels go on last, on a patch of paper, and are skipped where they would collide. */
  private drawFaultLabels(ctx: CanvasRenderingContext2D, tl: Timeline) {
    const taken: { x0: number; x1: number; y: number }[] = [];
    ctx.font = font(13, 600);
    const order = [...tl.faults].sort((a, b) => Number(this.isSel('fault', b.i)) - Number(this.isSel('fault', a.i)));
    for (const s of order) {
      const f = tl.report.scenario.faults[s.i];
      if (!f || !this.visible(s.t0, s.t1)) continue;
      const r = this.faultRects(f, s.t0, s.t1)[0];
      if (!r) continue;
      const text = faultLabel(f), tw = ctx.measureText(text).width, x = Math.max(r.x + 4, GUTTER + 3), y = r.y + 8;
      const sel = this.isSel('fault', s.i);
      if (!sel && (tw + 8 > r.x + r.w - x || taken.some((q) => Math.abs(q.y - y) < 14 && x < q.x1 + 4 && x + tw > q.x0 - 4))) continue;
      taken.push({ x0: x, x1: x + tw, y });
      ctx.fillStyle = this.pal.sheet;
      ctx.fillRect(x - 3, y - 8, tw + 6, 15);
      ctx.fillStyle = this.pal.ink;
      ctx.fillText(text, x, y + 0.5);
    }
  }
  private isSel(kind: 'msg' | 'op' | 'fault', id: number) { return this.selection?.kind === kind && this.selection.id === id; }

  private drawMessages(ctx: CanvasRenderingContext2D, tl: Timeline) {
    const crowd = tl.messageIndex.startsWithin(this.view.t0, this.view.t1);
    const thin = new PixelThinner(Math.ceil(this.w), Math.min(8, Math.max(1, crowd / 2500)));
    const groups = new Map<string, { colour: string; vote: boolean; reply: boolean; path: Path2D; paths: Path2D[]; n: number }>();
    const marks = new Path2D();
    let drawn = 0;
    tl.messageIndex.query(this.view.t0, this.view.t1, (i) => {
      const m = tl.messages[i]!, x0 = this.x(m.t0), x1 = this.x(m.t1), vote = m.type.startsWith('vote'), reply = m.type.endsWith('reply');
      if (!thin.take(m.from * 256 + m.to * 16 + (vote ? 2 : 0) + (reply ? 1 : 0) + (m.fate === 'recv' ? 0 : 4), x0, x1)) return;
      drawn++;
      const key = `${m.term % 6}${m.term === 0}${vote}${reply}`;
      let g = groups.get(key);
      if (!g) groups.set(key, (g = { colour: termColour(this.pal, m.term), vote, reply, path: new Path2D(), paths: [], n: 0 }));
      // Rasterisers slow down badly on one path with thousands of crossing lines.
      if (g.n++ % 256 === 0) g.paths.push((g.path = new Path2D()));
      const y0 = this.nodeY(m.from), y = this.endY(m);
      g.path.moveTo(x0, y0); g.path.lineTo(x1, y);
      if (m.dup !== null) { g.path.moveTo(x0, y0); g.path.lineTo(this.x(m.dup), y); }
      if (m.fate !== 'recv' && m.fate !== 'in-flight') { marks.moveTo(x1 - 3.5, y - 3.5); marks.lineTo(x1 + 3.5, y + 3.5); marks.moveTo(x1 + 3.5, y - 3.5); marks.lineTo(x1 - 3.5, y + 3.5); }
    });
    // Fade as the sheet fills up, or a whole run would be one dark slab.
    const density = drawn / Math.max(1, this.plot);
    const alpha = Math.min(0.85, Math.max(0.13, 0.7 / Math.sqrt(1 + density * 3)));
    for (const g of groups.values()) {
      ctx.globalAlpha = g.vote ? Math.min(1, alpha * 1.6) : g.reply ? alpha * 0.6 : alpha;
      ctx.lineWidth = g.vote ? 1.6 : 1.2;
      ctx.setLineDash(g.vote ? [5, 3] : []);
      ctx.strokeStyle = g.colour;
      for (const path of g.paths) ctx.stroke(path);
    }
    ctx.setLineDash([]);
    ctx.globalAlpha = Math.min(1, alpha * 1.8);
    ctx.lineWidth = 1.6;
    ctx.strokeStyle = this.pal.ink;
    ctx.stroke(marks);
    ctx.globalAlpha = 1;
  }

  /** Lost messages stop short of the lane; ones dropped on arrival reach it. */
  private endY(m: Msg) {
    const a = this.nodeY(m.from), b = this.nodeY(m.to);
    return m.stub ? a + (b - a) * 0.55 : b;
  }

  private drawNodes(ctx: CanvasRenderingContext2D, tl: Timeline) {
    const p = this.pal;
    for (const id of tl.nodeIds) {
      const y = this.nodeY(id), segs = tl.tracks.get(id)!.segments;
      let labelEnd = 0, lastTerm = -1;
      for (const s of segs) {
        if (!this.visible(s.t0, s.t1)) continue;
        const x0 = Math.max(this.x(s.t0), GUTTER - 2), x1 = Math.min(this.x(s.t1), this.w + 2), wpx = Math.max(1, x1 - x0);
        ctx.fillStyle = ctx.strokeStyle = termColour(p, s.term);
        if (!s.up) {
          ctx.strokeStyle = p.ink; ctx.lineWidth = 2; ctx.setLineDash([2, 5]);
          ctx.beginPath(); ctx.moveTo(x0, y); ctx.lineTo(x1, y); ctx.stroke(); ctx.setLineDash([]);
          lastTerm = -1;
          continue;
        }
        if (s.role === 'leader') ctx.fillRect(x0, y - 7, wpx, 14);
        else if (s.role === 'follower') ctx.fillRect(x0, y - 1.5, wpx, 3);
        else {
          ctx.fillStyle = p.sheet; ctx.fillRect(x0, y - 7, wpx, 14);
          ctx.save(); ctx.beginPath(); ctx.rect(x0, y - 7, wpx, 14); ctx.clip();
          ctx.lineWidth = s.role === 'candidate' ? 2 : 1;
          ctx.beginPath();
          for (let x = x0 - 14 - (x0 % 6); x < x1; x += 6) { ctx.moveTo(x, y + 7); ctx.lineTo(x + 14, y - 7); }
          ctx.stroke(); ctx.restore();
          if (wpx > 3) { ctx.lineWidth = 1; ctx.strokeRect(x0 + 0.5, y - 6.5, wpx - 1, 13); }
        }
        const text = s.role === 'leader' ? `leader, term ${s.term}` : `term ${s.term}`;
        if (s.role === 'leader') {
          ctx.font = font(13, 600);
          const tw = ctx.measureText(text).width;
          const short = `T${s.term}`, sw = ctx.measureText(short).width;
          ctx.fillStyle = p.onTerm;
          if (tw + 10 < wpx) ctx.fillText(text, x0 + 6, y + 0.5);
          else if (sw + 6 < wpx) ctx.fillText(short, x0 + 3, y + 0.5);
          labelEnd = x0 + (tw + 10 < wpx ? tw + 14 : sw + 8);
        } else if (s.term > 0 && s.term !== lastTerm) {
          ctx.font = font(12);
          const tw = ctx.measureText(text).width;
          if (x0 > labelEnd && x0 + tw + 3 < this.w && tw < wpx) {
            ctx.fillStyle = p.sheet; ctx.fillRect(x0 + 2, y + 5, tw + 4, 12);
            ctx.fillStyle = p.soft; ctx.fillText(text, x0 + 4, y + 11.5);
            labelEnd = x0 + tw + 10;
          }
        }
        lastTerm = s.term;
      }
    }
  }

  private opBox(o: OpSpan) {
    const x0 = this.x(o.t0), x1 = Math.max(x0 + 2, this.x(o.t1)), h0 = Math.min(16, this.layout.lanes.find((l) => l.kind === 'client')!.h - 3);
    return { x: x0, w: x1 - x0, y: TOP + this.layout.clientY(o.client) - h0 / 2, h: h0 };
  }
  private isCulprit(tl: Timeline, id: number) { return tl.report.violation?.ops.includes(id) ?? false; }

  private drawOps(ctx: CanvasRenderingContext2D, tl: Timeline) {
    const p = this.pal;
    const paint = (o: OpSpan) => {
      if (!this.visible(o.t0, o.t1)) return;
      const b = this.opBox(o), bad = this.isCulprit(tl, o.id), read = o.op === 'get';
      const x = Math.max(b.x, GUTTER - 3), wpx = Math.min(b.x + b.w, this.w + 3) - x - (b.w > 4 ? 1 : 0);
      ctx.globalAlpha = 1;
      ctx.fillStyle = bad ? p.alarm : read ? p.sheet : p.soft;
      ctx.fillRect(x, b.y, wpx, b.h);
      if ((read && !bad) || bad) { ctx.strokeStyle = bad ? p.alarm : p.soft; ctx.lineWidth = bad ? 2 : 1; ctx.strokeRect(x + 0.5, b.y + 0.5, Math.max(0.5, wpx - 1), b.h - 1); }
      ctx.font = font(12, bad ? 600 : 400);
      const text = opText(o), tw = ctx.measureText(text).width;
      if (tw + 8 < wpx && b.h > 11) { ctx.fillStyle = bad ? p.onAlarm : read ? p.ink : p.sheet; ctx.fillText(text, x + 4, b.y + b.h / 2 + 0.5); }
      else if (bad && b.h > 11) {
        // A culprit always gets its label: beside the bar, if there is room.
        const busy = tl.ops.filter((q) => q !== o && q.client === o.client).map((q) => this.opBox(q));
        const at = [x - tw - 6, x + wpx + 6].find((lx) => lx > GUTTER && lx + tw < this.w && !busy.some((q) => q.x < lx + tw + 4 && q.x + q.w > lx - 4));
        if (at !== undefined) { ctx.fillStyle = p.sheet; ctx.fillRect(at - 2, b.y, tw + 4, b.h); ctx.fillStyle = p.ink; ctx.fillText(text, at, b.y + b.h / 2 + 0.5); }
      }
    };
    for (const o of tl.ops) if (!this.isCulprit(tl, o.id)) paint(o);
    for (const o of tl.ops) if (this.isCulprit(tl, o.id)) paint(o);
  }

  private drawMoment(ctx: CanvasRenderingContext2D, tl: Timeline) {
    const v = tl.report.violation;
    if (!v || tl.moment === null || !this.visible(tl.moment, tl.moment)) return;
    const p = this.pal, x = this.x(tl.moment), y = this.hgt - BOTTOM;
    ctx.strokeStyle = ctx.fillStyle = p.alarm;
    ctx.lineWidth = 2;
    ctx.beginPath(); ctx.moveTo(x, TOP); ctx.lineTo(x, y); ctx.stroke();
    for (const n of v.nodes) {
      const ny = this.nodeY(n);
      ctx.lineWidth = 5; ctx.strokeStyle = p.sheet; ctx.beginPath(); ctx.arc(x, ny, 13, 0, 7); ctx.stroke();
      ctx.lineWidth = 3; ctx.strokeStyle = p.alarm; ctx.beginPath(); ctx.arc(x, ny, 13, 0, 7); ctx.stroke();
    }
    ctx.font = font(14, 600);
    const text = ruleTitle(v.rule), tw = ctx.measureText(text).width + 16;
    const left = Math.min(Math.max(GUTTER, x - tw / 2), this.w - tw);
    ctx.fillRect(left, y, tw, 21);
    ctx.fillStyle = p.onAlarm;
    ctx.fillText(text, left + 8, y + 11);
  }

  private drawOver(tl: Timeline) {
    const { ctx, w, h: hh } = prepare(this.over);
    const p = this.pal;
    ctx.textBaseline = 'middle';
    ctx.save();
    ctx.beginPath(); ctx.rect(GUTTER - 1, 0, w - GUTTER + 1, hh); ctx.clip();

    for (const s of [this.selection, this.hover]) this.drawEmphasis(ctx, tl, s);
    if (this.ghost) this.paintFault(ctx, this.ghost, this.ghost.at_us, this.ghost.at_us + this.ghost.dur_us, true);

    if (this.mark && this.visible(this.mark.t, this.mark.t)) {
      for (const n of this.mark.nodes) {
        if (!tl.nodeIds.includes(n)) continue;
        for (const [lw, c] of [[6, p.sheet], [2.5, p.ink]] as const) { ctx.lineWidth = lw; ctx.strokeStyle = c; ctx.beginPath(); ctx.arc(this.x(this.mark.t), this.nodeY(n), 13, 0, 7); ctx.stroke(); }
      }
    }
    if (this.time >= this.view.t0 && this.time <= this.view.t1) {
      // Messages in flight right now, as dots on their lines.
      let n = 0;
      tl.messageIndex.query(this.time, this.time, (i) => {
        const m = tl.messages[i]!;
        if (this.time > m.t1 || n++ > 400) return;
        const u = (this.time - m.t0) / Math.max(1, m.t1 - m.t0), y0 = this.nodeY(m.from);
        ctx.beginPath(); ctx.arc(this.x(this.time), y0 + (this.endY(m) - y0) * u, 4.5, 0, 7);
        ctx.fillStyle = termColour(p, m.term); ctx.fill();
        ctx.lineWidth = 1.5; ctx.strokeStyle = p.sheet; ctx.stroke();
      });
      const x = this.x(this.time);
      ctx.strokeStyle = p.ink; ctx.lineWidth = 1.5;
      ctx.beginPath(); ctx.moveTo(x, 20); ctx.lineTo(x, hh - BOTTOM); ctx.stroke();
      ctx.font = font(13, 600);
      const s = fmtTime(Math.round(this.time / 100) * 100, 100), tw = ctx.measureText(s).width + 12, left = Math.min(Math.max(GUTTER, x - tw / 2), w - tw);
      // Hide the axis labels it would cut, whole.
      ctx.fillStyle = p.sheet;
      for (const l of this.labels) if (l.x < left + tw + 6 && l.x + l.w > left - 6) ctx.fillRect(l.x - 1, 1, l.w + 2, 18);
      ctx.fillStyle = p.ink; ctx.fillRect(left, 1, tw, 20);
      ctx.fillStyle = p.bg; ctx.fillText(s, left + 6, 11.5);
    }
    ctx.restore();
    this.showTip(tl);
  }

  private drawEmphasis(ctx: CanvasRenderingContext2D, tl: Timeline, s: Hit) {
    const p = this.pal;
    if (s?.kind === 'msg') {
      const m = tl.messages.find((q) => q.id === s.id);
      if (!m) return;
      const x0 = this.x(m.t0), y0 = this.nodeY(m.from), x1 = this.x(m.t1), y1 = this.endY(m);
      for (const [lw, c] of [[7, p.sheet], [3, termColour(p, m.term)]] as const) {
        ctx.lineWidth = lw; ctx.strokeStyle = c; ctx.beginPath(); ctx.moveTo(x0, y0); ctx.lineTo(x1, y1); ctx.stroke();
      }
      ctx.fillStyle = p.ink;
      ctx.beginPath(); ctx.arc(x0, y0, 4, 0, 7); ctx.fill();
      const a = Math.atan2(y1 - y0, x1 - x0);
      ctx.beginPath(); ctx.moveTo(x1, y1); ctx.lineTo(x1 - 10 * Math.cos(a - 0.4), y1 - 10 * Math.sin(a - 0.4)); ctx.lineTo(x1 - 10 * Math.cos(a + 0.4), y1 - 10 * Math.sin(a + 0.4)); ctx.fill();
    } else if (s?.kind === 'op') {
      const o = tl.ops.find((q) => q.id === s.id);
      if (!o) return;
      const b = this.opBox(o);
      ctx.strokeStyle = p.ink; ctx.lineWidth = 2; ctx.strokeRect(b.x - 2, b.y - 2, b.w + 3, b.h + 4);
      // Which nodes did the client talk to?
      ctx.setLineDash([3, 3]);
      for (const tr of o.tries) { ctx.beginPath(); ctx.moveTo(this.x(tr.t), b.y + b.h); ctx.lineTo(this.x(tr.t), this.nodeY(tr.to)); ctx.stroke(); ctx.beginPath(); ctx.arc(this.x(tr.t), this.nodeY(tr.to), 4, 0, 7); ctx.fillStyle = p.ink; ctx.fill(); }
      ctx.setLineDash([]);
    }
  }

  private showTip(tl: Timeline) {
    const lines = this.hoverAt && !this.drag ? this.describe(tl, this.hover, this.t(this.hoverAt.x)) : null;
    this.tip.hidden = !lines;
    if (!lines || !this.hoverAt) return;
    this.tip.replaceChildren(h('b', {}, lines[0]!), ...lines.slice(1).map((l) => h('span', {}, l)));
    const { x, y } = this.hoverAt, tw = this.tip.offsetWidth, th = this.tip.offsetHeight;
    this.tip.style.left = `${Math.max(4, x + 16 + tw > this.w ? x - tw - 14 : x + 16)}px`;
    this.tip.style.top = `${Math.min(Math.max(4, y + 14), this.hgt - th - 4)}px`;
  }

  describe(tl: Timeline, s: Hit, at: number): string[] | null {
    const time = (t: number) => fmtTime(Math.round(t));
    if (s?.kind === 'msg') {
      const m = tl.messages.find((q) => q.id === s.id);
      if (!m) return null;
      const fate = m.fate === 'recv' ? `arrived after ${time(m.t1 - m.t0)}` : m.fate === 'in-flight' ? 'still on its way when the run ended'
        : ({ loss: 'lost by the network', partition: 'stopped by a partition or a cut link', down: 'the receiver was down', paused: 'the receiver was paused' }[m.fate] ?? `dropped: ${m.fate}`);
      return [`n${m.from} → n${m.to}: ${m.type.replace('-', ' ')}, term ${m.term}`, ...(m.info ? [m.info] : []), `sent ${time(m.t0)}, ${fate}`, ...(m.dup !== null ? [`delivered again at ${time(m.dup)}`] : [])];
    }
    if (s?.kind === 'op') {
      const o = tl.ops.find((q) => q.id === s.id);
      if (!o) return null;
      return [opText(o), `client ${o.client}, op ${o.id}`, o.open ? `asked ${time(o.t0)}, never answered` : `asked ${time(o.t0)}, answered ${time(o.t1)}`,
        ...(o.tries.length > 1 ? [`tried ${o.tries.map((q) => `n${q.to}`).join(', ')}`] : [])];
    }
    if (s?.kind === 'fault' || s?.kind === 'edge') {
      const f = tl.report.scenario.faults[s.id];
      return f ? [faultLabel(f), `from ${time(f.at_us)} for ${time(f.dur_us)}`, 'drag to move, drag an edge to resize'] : null;
    }
    if (s?.kind === 'node') {
      const n = tl.nodeAt(s.id, at);
      return n ? [`n${n.n}: ${n.up ? n.role : 'down'}, term ${n.term}`, `committed ${n.commit}, applied ${n.applied}`, `at ${time(at)}`] : null;
    }
    return null;
  }

  // ---- interaction --------------------------------------------------------------------------

  private hit(x: number, y: number, coarse: boolean): Hit {
    const tl = this.tl;
    if (!tl || x < GUTTER || y < TOP || y > this.hgt - BOTTOM) return null;
    const lane = this.layout.laneAt(y - TOP), t = this.t(x), slack = coarse ? 14 : 5;
    if (lane.kind === 'client') {
      let best: OpSpan | null = null, d = slack + 1;
      for (const o of tl.ops) {
        if (o.client !== lane.id) continue;
        const b = this.opBox(o), dist = Math.max(b.x - x, x - b.x - b.w, 0);
        if (dist < d) { d = dist; best = o; }
      }
      return best && { kind: 'op', id: best.id };
    }
    // The upper strip of a fault is its handle; its edges resize.
    for (let k = tl.faults.length - 1; k >= 0; k--) {
      const s = tl.faults[k]!, f = tl.report.scenario.faults[s.i];
      if (!f) continue;
      const end = f.at_us + f.dur_us;
      for (const r of this.faultRects(f, f.at_us, end)) {
        if (y < r.y || y > r.y + r.h) continue;
        const sel = this.isSel('fault', s.i);
        if (sel || y < r.y + 16) {
          if (Math.abs(x - r.x - r.w) < slack) return { kind: 'edge', id: s.i, side: 1 };
          if (Math.abs(x - r.x) < slack) return { kind: 'edge', id: s.i, side: 0 };
          if (x > r.x && x < r.x + r.w) return { kind: 'fault', id: s.i };
        }
      }
    }
    let msg: Msg | null = null, d: number = slack + 1;
    const near = this.t(x + slack) - t;
    tl.messageIndex.query(t - near, t + near, (i) => {
      const m = tl.messages[i]!, q = segmentDistance(x, y, this.x(m.t0), this.nodeY(m.from), this.x(m.t1), this.endY(m));
      if (q < d) { d = q; msg = m; }
    });
    if (msg && Math.abs(y - TOP - lane.y) > 8) return { kind: 'msg', id: (msg as Msg).id };
    return Math.abs(y - TOP - lane.y) < 12 ? { kind: 'node', id: lane.id } : null;
  }

  private at(e: PointerEvent | WheelEvent) { const r = this.over.getBoundingClientRect(); return { x: e.clientX - r.left, y: e.clientY - r.top }; }

  private cursor() {
    const c = this.drag?.mode === 'pan' && this.drag.moved ? 'panning' : this.tool ? 'draw' : this.hover?.kind === 'edge' ? 'ew' : this.hover?.kind === 'fault' ? 'move' : this.hover ? 'pointer' : '';
    this.over.dataset.cursor = c;
  }

  private down(e: PointerEvent) {
    if (e.button !== 0 || !this.tl) return;
    const q = this.at(e);
    this.pointers.set(e.pointerId, q);
    this.over.setPointerCapture(e.pointerId);
    if (this.pointers.size === 2) {
      this.ghost = null;
      this.drag = { mode: 'pan', ...q, moved: true, v: this.view, hit: null, pinch: this.fingers().gap };
      return;
    }
    const hit = this.tool ? null : this.hit(q.x, q.y, e.pointerType === 'touch');
    const editable = hit?.kind === 'edge' || (hit?.kind === 'fault' && (e.pointerType !== 'touch' || this.isSel('fault', hit.id)));
    this.drag = { mode: this.tool ? 'draw' : q.y < TOP ? 'scrub' : editable ? 'edit' : 'pan', ...q, moved: false, v: this.view, hit, pinch: 0 };
    if (this.drag.mode === 'scrub') this.on.onSeek(this.clampT(this.t(q.x)));
    cancelAnimationFrame(this.anim);
  }

  private fingers() {
    const xs = [...this.pointers.values()].map((q) => q.x), a = xs[0] ?? 0, b = xs[1] ?? a;
    return { gap: Math.max(20, Math.abs(a - b)), mid: (a + b) / 2 };
  }

  private clampT(t: number) { return Math.min(Math.max(0, t), this.tl?.end ?? 0); }

  private move(e: PointerEvent) {
    const q = this.at(e), d = this.drag, tl = this.tl;
    if (!tl) return;
    if (this.pointers.has(e.pointerId)) this.pointers.set(e.pointerId, q);
    if (!d) {
      this.hover = this.tool ? null : this.hit(q.x, q.y, e.pointerType === 'touch');
      this.hoverAt = q;
      this.cursor();
      this.paint();
      return;
    }
    if (d.pinch && this.pointers.size === 2) {
      const { gap, mid } = this.fingers();
      this.setView(zoomAt(d.v, d.pinch / gap, xToT(d.v, this.plot, mid - GUTTER), this.bounds()));
      return;
    }
    if (Math.hypot(q.x - d.x, q.y - d.y) > 4) d.moved = true;
    if (!d.moved) return;
    const dt = ((q.x - d.x) / this.plot) * (this.view.t1 - this.view.t0);
    if (d.mode === 'pan') this.setView(pan(d.v, -dt, this.bounds()));
    else if (d.mode === 'scrub') this.on.onSeek(this.clampT(this.t(q.x)));
    else if (d.mode === 'draw') { this.ghost = this.drawn(tl.report.scenario, d, q); this.paint(); }
    else if (d.hit?.kind === 'fault' || d.hit?.kind === 'edge') { this.ghost = this.edited(tl.report.scenario, d.hit, dt, q.y); this.paint(); }
    this.cursor();
  }

  /** The fault a drag describes: its span in time, and the lanes it crosses. */
  private drawn(s: Scenario, a: { x: number; y: number }, b: { x: number; y: number }): Fault | null {
    if (!this.tool) return null;
    const node = (y: number) => { const l = this.layout.laneAt(y - TOP); return l.kind === 'node' && l.id <= s.nodes ? l.id : 1; };
    const n0 = node(a.y), n1 = node(b.y), t0 = this.clampT(this.t(Math.min(a.x, b.x))), t1 = this.clampT(this.t(Math.max(a.x, b.x)));
    const f = blankFault(this.tool, t0, s, n0);
    if (Math.abs(b.x - a.x) > 8) f.dur_us = Math.max(1000, Math.round(t1 - t0));
    if (f.kind === 'partition') {
      const lo = Math.min(n0, n1), hi = Math.max(n0, n1), group = Array.from({ length: hi - lo + 1 }, (_, i) => lo + i);
      if (group.length < s.nodes) f.group = group;
    }
    if (f.kind === 'cut-link' && n0 !== n1) f.to = n1;
    return f;
  }

  private edited(s: Scenario, hit: Handle, dt: number, y: number): Fault | null {
    const f = s.faults[hit.id];
    if (!f) return null;
    if (hit.kind === 'edge') {
      if (hit.side === 1) return { ...f, dur_us: Math.max(1000, Math.round(f.dur_us + dt)) };
      const at = Math.min(Math.max(0, f.at_us + dt), f.at_us + f.dur_us - 1000);
      return { ...f, at_us: Math.round(at), dur_us: Math.round(f.at_us + f.dur_us - at) };
    }
    const g: Fault = { ...f, at_us: Math.max(0, Math.round(f.at_us + dt)) };
    const lane = this.layout.laneAt(y - TOP);
    if ('node' in g && lane.kind === 'node' && lane.id <= s.nodes) g.node = lane.id;
    return g;
  }

  private up(e: PointerEvent) {
    const q = this.at(e), d = this.drag, tl = this.tl;
    this.pointers.delete(e.pointerId);
    if (this.pointers.size) return;
    this.drag = null;
    const ghost = this.ghost;
    this.ghost = null;
    if (d && tl) {
      if (d.mode === 'draw') { const f = ghost ?? this.drawn(tl.report.scenario, d, q); if (f) this.on.onDrawFault(f); }
      else if (d.mode === 'edit' && ghost && d.hit) this.on.onEditFault(d.hit.id, ghost);
      else if (!d.moved && d.mode !== 'scrub') {
        const hit = d.hit;
        if (hit?.kind === 'edge') this.on.onSelect({ kind: 'fault', id: hit.id });
        else if (hit?.kind === 'fault') this.on.onSelect(hit);
        else if (hit?.kind === 'msg' || hit?.kind === 'op') this.on.onSelect({ kind: hit.kind, id: hit.id });
        else { this.on.onSelect(null); this.on.onSeek(this.clampT(this.t(q.x))); }
      }
    }
    if (e.pointerType === 'touch') { this.hover = null; this.hoverAt = null; }
    this.cursor();
    this.paint();
  }

  private wheel(e: WheelEvent) {
    const tl = this.tl;
    if (!tl) return;
    const unit = e.deltaMode === 1 ? 16 : 1, dx = (e.shiftKey ? e.deltaY : e.deltaX) * unit, dy = e.shiftKey ? 0 : e.deltaY * unit;
    const whole = this.view.t0 <= 0 && this.view.t1 >= tl.end;
    if (whole && dy >= 0 && !e.ctrlKey) return; // nothing left to zoom out of: let the page scroll
    e.preventDefault();
    if (Math.abs(dx) > Math.abs(dy)) this.setView(pan(this.view, (dx / this.plot) * (this.view.t1 - this.view.t0), this.bounds()));
    else this.setView(zoomAt(this.view, Math.exp(Math.min(120, Math.max(-120, dy)) * (e.ctrlKey ? 0.01 : 0.0022)), this.t(Math.max(GUTTER, this.at(e).x)), this.bounds()));
  }
}

/** The whole run in one strip: a slider for time, with the diagram's window marked on it. */
export class Overview {
  private tl: Timeline | null = null;
  private pal!: Palette;
  private frame = 0;
  private time = 0;
  private view: Window = { t0: 0, t1: 1 };
  private readonly still = document.createElement('canvas');
  private stale = true;

  constructor(private readonly canvas: HTMLCanvasElement, seek: (t: number) => void) {
    new ResizeObserver(() => { this.stale = true; this.paint(); }).observe(canvas);
    const go = (e: PointerEvent) => {
      const r = canvas.getBoundingClientRect();
      if (this.tl) seek(Math.min(1, Math.max(0, (e.clientX - r.left - GUTTER) / (r.width - GUTTER))) * this.tl.end);
    };
    canvas.addEventListener('pointerdown', (e) => { canvas.setPointerCapture(e.pointerId); go(e); });
    canvas.addEventListener('pointermove', (e) => { if (e.buttons) go(e); });
  }
  setPalette(p: Palette) { this.pal = p; this.stale = true; this.paint(); }
  setTimeline(tl: Timeline) { this.tl = tl; this.stale = true; this.canvas.setAttribute('aria-valuemax', String(Math.round(tl.end / 1000))); this.canvas.setAttribute('aria-valuemin', '0'); this.paint(); }
  setTime(t: number) {
    this.time = t;
    this.canvas.setAttribute('aria-valuenow', String(Math.round(t / 1000)));
    this.canvas.setAttribute('aria-valuetext', fmtTime(Math.round(t)));
    this.paint();
  }
  setView(v: Window) { this.view = v; this.paint(); }

  private paint() {
    if (this.frame) return;
    this.frame = requestAnimationFrame(() => { this.frame = 0; if (this.tl) this.draw(this.tl); });
  }

  private draw(tl: Timeline) {
    const { ctx, w, h: hh } = prepare(this.canvas), p = this.pal, x = (t: number) => GUTTER + (t / tl.end) * (w - GUTTER);
    if (this.stale) { this.stale = false; this.drawStill(tl, hh, x); }
    ctx.save(); ctx.setTransform(1, 0, 0, 1, 0, 0); ctx.drawImage(this.still, 0, 0); ctx.restore();
    const a = x(this.view.t0), b = Math.max(a + 3, x(this.view.t1));
    ctx.fillStyle = p.sheet; ctx.globalAlpha = 0.62;
    ctx.fillRect(GUTTER, 0, a - GUTTER, hh); ctx.fillRect(b, 0, w - b, hh);
    ctx.globalAlpha = 1;
    ctx.strokeStyle = p.soft; ctx.lineWidth = 1;
    ctx.strokeRect(Math.min(a, w - 4) + 0.5, 0.5, Math.max(2, b - a - 1), hh - 1);
    ctx.fillStyle = p.ink; ctx.fillRect(x(this.time) - 1, 0, 2, hh);
  }

  private drawStill(tl: Timeline, hh: number, x: (t: number) => number) {
    const p = this.pal, dpr = Math.min(3, devicePixelRatio || 1);
    this.still.width = this.canvas.width; this.still.height = this.canvas.height;
    const ctx = this.still.getContext('2d')!;
    ctx.scale(dpr, dpr);
    const row = (hh - 12) / tl.nodeIds.length;
    tl.nodeIds.forEach((id, i) => {
      const y = 6 + row * (i + 0.5);
      for (const s of tl.tracks.get(id)!.segments) {
        const a = x(s.t0), b = Math.max(a + 1, x(s.t1)), t = s.up ? (s.role === 'follower' ? 1.2 : Math.min(6, row - 1)) : 0;
        ctx.fillStyle = termColour(p, s.term);
        if (t) ctx.fillRect(a, y - t / 2, b - a, t);
      }
    });
    ctx.fillStyle = p.ink; ctx.globalAlpha = 0.14;
    for (const f of tl.faults) {
      const fault = tl.report.scenario.faults[f.i];
      if (fault) for (const n of faultNodes(fault)) { const i = tl.nodeIds.indexOf(n); if (i >= 0) ctx.fillRect(x(f.t0), 6 + row * i + 0.5, Math.max(1.5, x(f.t1) - x(f.t0)), row - 1); }
    }
    ctx.globalAlpha = 1;
    if (tl.moment !== null) { ctx.fillStyle = p.alarm; const m = x(tl.moment); ctx.fillRect(m - 1.5, 0, 3, hh); ctx.beginPath(); ctx.moveTo(m - 6, 0); ctx.lineTo(m + 6, 0); ctx.lineTo(m, 8); ctx.fill(); }
  }
}

/** One square per seed, in seed order. When the sheet is full it starts over in another ink. */
export class SeedField {
  private cols = 1;
  private rows = 1;
  private ctx: CanvasRenderingContext2D | null = null;
  private static readonly CELL = 9;
  constructor(private readonly canvas: HTMLCanvasElement, private readonly palette: () => Palette) {}
  start() {
    const { ctx, w, h: hh } = prepare(this.canvas);
    this.ctx = ctx;
    this.cols = Math.max(1, Math.floor(w / SeedField.CELL));
    this.rows = Math.max(1, Math.floor(hh / SeedField.CELL));
  }
  private place(i: number) {
    const k = i % (this.cols * this.rows);
    return { x: (k % this.cols) * SeedField.CELL, y: Math.floor(k / this.cols) * SeedField.CELL };
  }
  private cell(i: number, colour: string) {
    const { x, y } = this.place(i), ctx = this.ctx!;
    ctx.fillStyle = this.palette().sheet; ctx.fillRect(x, y, SeedField.CELL, SeedField.CELL);
    ctx.fillStyle = colour; ctx.fillRect(x + 1, y + 1, 7, 7);
  }
  /** Seeds `from`..`from + count`, counted from the start of the hunt. */
  passed(from: number, count: number) {
    if (!this.ctx) return;
    const p = this.palette(), page = this.cols * this.rows;
    for (let i = from; i < from + count; i++) this.cell(i, Math.floor(i / page) % 2 ? p.soft : p.gridMajor);
  }
  failed(at: number) {
    if (!this.ctx) return;
    const { x, y } = this.place(at), c = SeedField.CELL / 2;
    this.cell(at, this.palette().alarm);
    this.ctx.strokeStyle = this.palette().alarm; this.ctx.lineWidth = 3;
    this.ctx.beginPath(); this.ctx.arc(x + c, y + c, 20, 0, 7); this.ctx.stroke();
  }
}
