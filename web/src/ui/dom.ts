type Props = Record<string, string | number | boolean | null | undefined | ((e: Event) => void)>;

/** Small element builder. Children are text or nodes, never markup: traces and links are untrusted. */
export function h<K extends keyof HTMLElementTagNameMap>(tag: K, props: Props = {}, ...children: (Node | string | null)[]): HTMLElementTagNameMap[K] {
  const el = document.createElement(tag);
  for (const [k, v] of Object.entries(props)) {
    if (v === null || v === undefined || v === false) continue;
    if (typeof v === 'function') el.addEventListener(k.slice(2), v);
    else el.setAttribute(k, v === true ? '' : String(v));
  }
  el.append(...children.filter((c) => c !== null));
  return el;
}

export function $<T extends Element = HTMLElement>(id: string): T {
  const el = document.getElementById(id);
  if (!el) throw new Error(`missing #${id}`);
  return el as unknown as T;
}

export const reducedMotion = () => matchMedia('(prefers-reduced-motion: reduce)').matches;
export const int = (n: number) => n.toLocaleString('en-US');

export const TERM_COLOURS = 6;
export interface Palette {
  ink: string; soft: string; bg: string; sheet: string; grid: string; gridMajor: string; onTerm: string; alarm: string; onAlarm: string; quiet: string; terms: string[];
}

/** Canvas cannot use CSS variables, so they are resolved through a probe element. */
export function readPalette(): Palette {
  const probe = h('span', { style: 'display:none' });
  document.body.append(probe);
  const get = (name: string) => { probe.style.color = `var(--${name})`; return getComputedStyle(probe).color; };
  const p: Palette = {
    ink: get('ink'), soft: get('soft'), bg: get('bg'), sheet: get('sheet'), grid: get('grid'), gridMajor: get('grid-major'),
    onTerm: get('on-term'), alarm: get('alarm'), onAlarm: get('on-alarm'), quiet: get('quiet-term'),
    terms: Array.from({ length: TERM_COLOURS }, (_, i) => get(`term${i}`)),
  };
  probe.remove();
  return p;
}
/** Term 0 is "no term yet" and gets a neutral; the rest cycle, always beside the number. */
export const termColour = (p: Palette, term: number) => (term === 0 ? p.quiet : p.terms[(term - 1) % TERM_COLOURS]!);
export const termVar = (term: number) => (term === 0 ? 'var(--quiet-term)' : `var(--term${(term - 1) % TERM_COLOURS})`);

/** Sizes a canvas to its box in device pixels and returns a context in CSS pixels. */
export function prepare(canvas: HTMLCanvasElement): { ctx: CanvasRenderingContext2D; w: number; h: number } {
  const w = canvas.clientWidth, hh = canvas.clientHeight, dpr = Math.min(3, devicePixelRatio || 1);
  if (canvas.width !== Math.round(w * dpr) || canvas.height !== Math.round(hh * dpr)) {
    canvas.width = Math.round(w * dpr);
    canvas.height = Math.round(hh * dpr);
  }
  const ctx = canvas.getContext('2d')!;
  ctx.setTransform(dpr, 0, 0, dpr, 0, 0);
  ctx.clearRect(0, 0, w, hh);
  return { ctx, w, h: hh };
}
export const FONT = "Barlow, 'Roboto Condensed', 'Arial Narrow', system-ui, sans-serif";
