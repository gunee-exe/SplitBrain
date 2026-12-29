import './style.css';
import { startEngines } from './engine/client';
import { EngineCrash, type Engine } from './engine/core';
import { runHunt, type HuntOutcome } from './engine/hunt';
import { currentBeat, digest, dwellMs, nextTurn } from './model/beats';
import { findOpening } from './model/opening';
import { isSeed, parseHash, toHash } from './model/permalink';
import { FAULT_NAMES, insertFault, removeFault, sameScenario as same, sizeOf, updateFault, withNodes, type Size, type ToolKind } from './model/scenario';
import { BUG_STORIES, bugTitle, opText, ruleTitle, tell } from './model/story';
import { dare, reasons } from './model/survival';
import { buildTimeline, nextStop, prevStop, type Timeline } from './model/timeline';
import { fmtTime, type Window } from './model/view';
import type { Beat, Report, Scenario, Story } from './types';
import { Overview, SeedField, SpaceTime, type Selection } from './ui/chart';
import { $, FONT, TERM_COLOURS, h, int, readPalette, reducedMotion, termVar, type Palette } from './ui/dom';
import { ClusterPanel, EventList, TOOLS, renderFaults } from './ui/panels';

const DEFAULT_BUG = 'forget-vote';
/** Longer stories start out with their turning points only. */
const MAX_BEATS = 40;
const SPEEDS = [1, 2, 5, 10, 25, 50, 100, 250];
const pause = (ms: number) => new Promise((r) => setTimeout(r, ms));
const message = (e: unknown) => (e instanceof Error ? e.message : String(e));

let engines: Engine[] = [];
let bug = DEFAULT_BUG; // '' is the correct engine
let from = '1';
let limit = 20_000;
let report: Report | null = null;
let tl: Timeline | null = null;
let time = 0;
let playing = 0;
let speed = 25; // times slower than real time
let selection: Selection = null;
let tool: ToolKind | null = null;
let busy: 'hunt' | 'shrink' | null = null;
let abort = new AbortController();
let palette: Palette = readPalette();
/** The failure as the hunt found it, and its minimal form. */
let found: Scenario | null = null;
let minimal: Scenario | null = null;
const past: Scenario[] = [];
let runNo = 0;
/** Overrides the usual verdict, for example after a hunt that found nothing. */
let headline: { title: string; body: string } | null = null;
let beats: Beat[] = [];
/** While the visitor draws faults: how many runs they have tried. */
let challenge: { runs: number } | null = null;
/** The scenario last asked for, which outlives a crash of the engine. */
let asked: Scenario | null = null;

// ---- views ----------------------------------------------------------------------------------

const chart = new SpaceTime($<HTMLCanvasElement>('base'), $<HTMLCanvasElement>('over'), $('tip'), {
  onWindow: (v) => overview.setView(v),
  onSeek: (t) => { stop(); seek(t); },
  onSelect: select,
  onDrawFault: (f) => { const s = current(); if (!s) return; setTool(null); const r = insertFault(s, f); edit(r.scenario, { kind: 'fault', id: r.index }); },
  onEditFault: (i, patch) => { const s = current(); if (!s) return; const r = updateFault(s, i, patch); edit(r.scenario, { kind: 'fault', id: r.index }); },
});
const overview = new Overview($<HTMLCanvasElement>('overview'), (t) => { stop(); seek(t); });
const field = new SeedField($<HTMLCanvasElement>('field'), () => palette);
const cluster = new ClusterPanel($('cluster'));
const events = new EventList($('events'), (t) => { stop(); seek(t); });
const current = () => report?.scenario ?? null;

function applyPalette() {
  palette = readPalette();
  chart.setPalette(palette);
  overview.setPalette(palette);
}

function seek(t: number) {
  if (!tl) return;
  time = Math.min(Math.max(0, t), tl.end);
  chart.setTime(time);
  overview.setTime(time);
  $('now').textContent = fmtTime(Math.round(time));
  cluster.render(tl, time);
  if (!$('events').hidden) events.render(tl, time);
  followStory();
}

// ---- story ----------------------------------------------------------------------------------

const beatText = (b: Beat) => (b.kind === 'violation' ? `${ruleTitle(b.text.split(' ')[0]!)} (${b.text})` : b.text);

function setStory(s: Story | null, all = false) {
  beats = s ? (all ? s.beats : digest(s.beats, MAX_BEATS)) : [];
  $('story').hidden = !beats.length;
  $('beats').replaceChildren();
  if (s) {
    $('setting').textContent = s.setting;
    $('beats').replaceChildren(...beats.map((b) => h('li', {}, h('button', {
      type: 'button', class: 'beat', 'data-weight': b.weight, onclick: () => { stop(); seek(b.t); follow(); },
    }, h('time', {}, fmtTime(Math.round(b.t / 100) * 100, 100)), h('i'), h('span', {}, beatText(b))))));
    $('beats').scrollTop = 0;
    const more = s.beats.length - beats.length, b = $('all-beats');
    b.hidden = !more && !all;
    b.textContent = more ? `Show all ${int(s.beats.length)} steps` : 'Show the turning points only';
    b.onclick = () => setStory(s, more > 0);
  }
  followStory();
}

/** Marks the lines that have just happened, and brings them into view within the list. */
function followStory() {
  const at = currentBeat(beats, time), t = beats[at]?.t, list = $('beats');
  const now = beats.filter((b) => b.t === t);
  [...list.children].forEach((li, i) => {
    const b = li.firstElementChild!;
    b.toggleAttribute('data-later', i > at);
    if (beats[i]!.t === t) b.setAttribute('aria-current', 'step'); else b.removeAttribute('aria-current');
  });
  const el = list.children[at] as HTMLElement | undefined;
  if (el && (el.offsetTop < list.scrollTop + 30 || el.offsetTop + el.offsetHeight > list.scrollTop + list.clientHeight - 60)) list.scrollTop = el.offsetTop - list.clientHeight * 0.45;
  const cap = $('caption');
  cap.hidden = !beats.length;
  // Of several things at one instant the last two say the most.
  cap.textContent = now.slice(-2).map((b) => (b.kind === 'violation' ? ruleTitle(b.text.split(' ')[0]!) : b.text)).join('. ');
  chart.setMark(t === undefined ? null : { t, nodes: now.some((b) => b.weight === 'broken') ? [] : now.flatMap((b) => b.nodes) });
}

/** Brings the playhead into the window if it has left it. */
function follow() {
  const v = chart.view, span = v.t1 - v.t0;
  if (!tl || (time >= v.t0 && time <= v.t1)) return;
  const t0 = Math.min(Math.max(0, time - span * 0.15), Math.max(0, tl.end - span));
  chart.setView({ t0, t1: t0 + span });
}

function select(s: Selection) {
  selection = s;
  chart.setSelection(s);
  if (s?.kind === 'fault') showTab('faults');
  drawFaultPanel();
  if (tl) drawVerdict();
}

function drawFaultPanel() {
  if (!tl) return;
  renderFaults($('faults'), tl, selection?.kind === 'fault' ? selection.id : null, {
    select: (i) => select(i === null ? null : { kind: 'fault', id: i }),
    edit: (i, patch) => { const r = updateFault(current()!, i, patch); edit(r.scenario, { kind: 'fault', id: r.index }); },
    remove: dropFault,
    add: (f) => { const r = insertFault(current()!, f); edit(r.scenario, { kind: 'fault', id: r.index }); },
    now: () => time,
  });
}
const dropFault = (i: number) => edit(removeFault(current()!, i), null);

// ---- verdict --------------------------------------------------------------------------------

function ledger(a: Size, b: Size | null) {
  const rows: [string, (s: Size) => string][] = [
    ['faults', (s) => int(s.faults)], ['client ops', (s) => int(s.ops)], ['nodes', (s) => int(s.nodes)], ['time', (s) => `${(s.ms / 1000).toFixed(s.ms < 1000 ? 2 : 1)} s`],
  ];
  const t = $('ledger');
  t.hidden = !b;
  if (b) t.replaceChildren(h('caption', {}, busy === 'shrink' ? 'Shrinking' : 'Found, then shrunk'), h('tbody', {}, ...rows.map(([name, f]) => h('tr', {}, h('th', { scope: 'row' }, name), h('td', {}, f(a)), h('td', {}, f(b))))));
}

const sentence = (s: string) => s.charAt(0).toUpperCase() + s.slice(1) + (/[.!?]$/.test(s) ? '' : '.');

/** The engine's word, put in terms of the challenge if there is one. */
function verdictOf(r: Report, t: Timeline) {
  const plain = tell(r);
  if (r.violation || !challenge || r.stats.lin_unknown) return plain;
  return { ...plain, title: bug ? 'The bug stayed hidden' : 'Still standing', body: [...reasons(t).slice(0, 2), dare(r.scenario)].join(' ') };
}

function scoreboard(r: Report) {
  const t = $('ledger'), row = (name: string, value: string) => h('tr', {}, h('th', { scope: 'row' }, name), h('td', {}, value));
  t.hidden = false;
  t.replaceChildren(h('caption', {}, bug ? 'You against the bug' : 'You against correct Raft'), h('tbody', {},
    row('runs you tried', int(challenge?.runs ?? 0)), row('faults placed', int(r.scenario.faults.length)),
    row('requests answered', `${int(r.stats.ops_ok)} of ${int(r.stats.ops_total)}`), row('rules broken', r.violation ? '1' : 'none')));
}

function drawVerdict() {
  if (!report || !tl) return;
  const v = report.violation, told = verdictOf(report, tl), box = $('verdict'), shrinking = busy === 'shrink';
  box.dataset.tone = headline ? 'idle' : told.tone;
  $('title').textContent = shrinking ? 'Found one. Shrinking it…' : (headline?.title ?? told.title);
  $('body').textContent = shrinking ? 'Taking faults, clients and time away for as long as the same rule still breaks.'
    : (headline?.body ?? [told.body, v?.detail ? sentence(v.detail) : ''].filter(Boolean).join(' '));
  const culprits = v && !shrinking ? tl.ops.filter((o) => v.ops.includes(o.id)) : [];
  const shown = culprits.slice(0, 5);
  $('culprits').replaceChildren(...shown.map((o) => h('li', {}, h('button', {
    type: 'button', 'aria-pressed': selection?.kind === 'op' && selection.id === o.id ? 'true' : 'false',
    onclick: () => { stop(); select({ kind: 'op', id: o.id }); seek(o.open ? o.t0 : o.t1); follow(); },
  }, `c${o.client}: ${opText(o)}`))), ...(culprits.length > 5 ? [h('li', {}, `and ${culprits.length - 5} more`)] : []));

  const acts: HTMLElement[] = [];
  if (headline && found === null && !challenge && !busy) acts.push(h('button', { type: 'button', class: 'main', onclick: () => void hunt() }, bug ? 'Hunt for one that fails' : 'Hunt anyway'));
  if (shrinking) acts.push(h('button', { type: 'button', onclick: () => abort.abort() }, 'Stop here'));
  else if (v) {
    acts.push(h('button', { type: 'button', class: 'main', id: 'replay', onclick: replay }, 'Play the failure'));
    if (found && minimal && !same(found, minimal)) {
      const s = current();
      if (same(s, minimal)) acts.push(h('button', { type: 'button', onclick: () => void show(found!, 'focus') }, 'See the original'));
      else acts.push(h('button', { type: 'button', onclick: () => void show(minimal!, 'focus') }, 'See the minimal one'));
    }
    if (!same(current(), minimal)) acts.push(h('button', { type: 'button', id: 'shrink', onclick: () => void shrink(current()!) }, 'Shrink it'));
  }
  $('acts').replaceChildren(...acts);
  $<HTMLButtonElement>('zfocus').hidden = !v;
}

function drawStatus(ms: number) {
  if (!report) return;
  const { stats: s, scenario, hash } = report, n = (x: number, one: string, many = `${one}s`) => `${int(x)} ${x === 1 ? one : many}`;
  $('status').textContent = [`Seed ${scenario.seed}`, n(s.events, 'event'), `${n(s.messages, 'message')} (${int(s.dropped)} lost)`, n(s.elections, 'election'), n(s.crashes, 'crash', 'crashes'),
    n(s.fsyncs, 'fsync'), `${int(s.ops_ok)} of ${int(s.ops_total)} ops answered`, `simulated in ${ms < 10 ? ms.toFixed(1) : Math.round(ms)} ms`, `trace ${hash}`].join(' · ');
}

// ---- running --------------------------------------------------------------------------------

type Place = 'focus' | 'whole' | 'keep';

function adopt(r: Report, place: Place, ms: number, t?: number | null) {
  // Someone looking at the whole run wants to go on seeing all of it when its length changes.
  if (place === 'keep' && tl && busy !== 'shrink' && chart.view.t0 <= 0 && chart.view.t1 >= tl.end) { place = 'whole'; t ??= time; }
  report = r;
  tl = buildTimeline(r);
  const v: Window | undefined = place === 'whole' ? { t0: 0, t1: tl.end } : place === 'focus' ? tl.focus : undefined;
  chart.setTimeline(tl, v);
  overview.setTimeline(tl);
  overview.setView(chart.view);
  chart.setSelection(selection);
  // Many lanes need more room than the window suggests.
  $('chart').style.minHeight = `${Math.min(640, 48 + tl.clientIds.length * 18 + tl.nodeIds.length * 48)}px`;
  // A run without a failure is shown from its end, with the logs filled in.
  seek(t ?? (place === 'keep' ? time : (tl.moment ?? tl.end)));
  drawVerdict();
  drawAbout();
  drawFaultPanel();
  drawKnobs();
  drawStatus(ms);
  $('over').setAttribute('aria-label', `Space-time diagram: ${tl.nodeIds.length} nodes, ${tl.ops.length} client operations, ${tl.messages.length} messages. ${tell(r).title}. The Events tab lists the same data as text.`);
}

/** Runs a scenario and shows it. A newer call wins over an older one still computing. */
async function show(s: Scenario, place: Place, t?: number | null): Promise<boolean> {
  const engine = engines[0], no = ++runNo;
  if (!engine) return false;
  try {
    asked = s;
    const start = performance.now(), r = await engine.run(s), took = performance.now() - start;
    if (no !== runNo) return false;
    // Worth telling if something broke, or if the visitor wants to know what their faults did.
    const next = !busy && (r.violation || (challenge && s.faults.length)) ? await engine.account(s) : null;
    if (no !== runNo) return false;
    present(r, place, took, next, t);
    return true;
  } catch (e) {
    if (no === runNo) { remember(s); problem(e); }
    return false;
  }
}

function present(r: Report, place: Place, took: number, next: Story | null, t?: number | null) {
  setStory(next);
  adopt(r, place, took, t);
  if (challenge) scoreboard(r);
  if (!busy) remember(r.scenario);
}
/** Puts the scenario in the address, so that a reload or a copied address brings it back. */
function remember(s: Scenario) {
  asked = s;
  try { history.replaceState(null, '', toHash(s)); } catch { /* sandboxed frames may forbid it */ }
}

function problem(e: unknown) {
  const crash = e instanceof EngineCrash;
  $('verdict').dataset.tone = 'bad';
  $('title').textContent = crash ? 'A node panicked and took the engine with it' : 'That did not work';
  $('body').textContent = crash
    ? `The code of a simulated node gave up in the middle of this scenario. In the browser that stops the whole engine, so there is no diagram to show; the native build reports it as “node-panic”. ${bug ? 'With a planted bug that can happen.' : 'With no bug planted that is a bug in splitbrain itself.'} The link reproduces it: open it here, or pass it to “splitbrain replay”. (${message(e)})`
    : message(e);
  $('shrinking').hidden = true;
  setStory(null);
  $('acts').replaceChildren(...(crash ? [h('button', { type: 'button', class: 'main', onclick: () => $('copy').click() }, 'Copy the link')] : []));
  $('culprits').replaceChildren();
}

function edit(s: Scenario, sel: Selection) {
  if (busy) return;
  const before = current();
  if (before && !same(before, s)) past.push(before);
  $<HTMLButtonElement>('undo').disabled = !past.length;
  headline = null;
  hint(null);
  stop();
  selection = sel;
  if (challenge) challenge.runs++; else ledger(sizeOf(s), null);
  void show(s, 'keep');
}
function undo() {
  const s = past.pop();
  $<HTMLButtonElement>('undo').disabled = !past.length;
  if (s && !busy) { selection = null; headline = null; void show(s, 'keep'); }
}

function setBusy(b: typeof busy) {
  busy = b;
  $('shrinking').hidden = b !== 'shrink';
  if (b !== 'shrink') { $('runs').textContent = ''; $('stairs').replaceChildren(); }
  const go = $('hunt');
  go.toggleAttribute('data-busy', b !== null);
  go.firstElementChild!.textContent = b ? 'Stop' : bug ? 'Hunt' : 'Hunt anyway';
  $<HTMLButtonElement>('sandbox').disabled = b !== null;
  $('hunting').hidden = b !== 'hunt';
  for (const x of document.querySelectorAll<HTMLButtonElement>('#tools button')) x.disabled = b !== null;
}

const rate = (n: number, ms: number) => `${int(n)} seed${n === 1 ? '' : 's'} in ${(ms / 1000).toFixed(ms < 10_000 ? 1 : 0)} s`;

async function hunt() {
  if (busy) { abort.abort(); return; }
  if (!engines.length) return;
  stop();
  setTool(null);
  hint(null);
  abort = new AbortController();
  const bugs = bug ? [bug] : [], first = BigInt(from), started = performance.now();
  setBusy('hunt');
  headline = null; found = null; minimal = null; selection = null; past.length = 0; challenge = null;
  setStory(null);
  $<HTMLButtonElement>('undo').disabled = true;
  ledger(sizeOf(current()!), null);
  $('verdict').dataset.tone = 'idle';
  $('title').textContent = bug ? `Hunting: ${bugTitle(bug).toLowerCase()}` : 'Trying to break the correct engine';
  $('body').textContent = 'Every square is one seed: a different cluster, a different workload and different faults, simulated from start to end and checked.';
  $('culprits').replaceChildren();
  $('acts').replaceChildren();
  $('tried').textContent = '0';
  $('rate').textContent = '';
  field.start();
  if (matchMedia('(max-width: 860px)').matches) $('stage').scrollIntoView({ block: 'start' });
  try {
    const local = engines[0]!.where === 'main thread';
    const out: HuntOutcome = await runHunt({
      engines, bugs, from, limit, targetMs: local ? 12 : 60, signal: abort.signal,
      onProgress: (p) => {
        field.passed(Number(BigInt(p.batch.from) - first), p.batch.count);
        $('tried').textContent = int(p.tried);
        $('rate').textContent = `seeds tried, ${int(Math.round((p.tried / p.ms) * 1000))} per second on ${engines.length} core${engines.length === 1 ? '' : 's'}`;
      },
    });
    if (out.crashed !== null) {
      setBusy(null);
      await show(await engines[0]!.generate(out.crashed, bugs), 'whole');
      return;
    }
    if (out.found) {
      field.failed(Number(BigInt(out.found.seed) - first));
      $('rate').textContent = `Seed ${out.found.seed} fails: ${ruleTitle(out.rule ?? '').toLowerCase()}`;
      await pause(Math.max(700, 1300 - (performance.now() - started)));
      found = out.found;
      setBusy('shrink'); // already, or the buttons of a finished run would flash up in between
      ledger(sizeOf(out.found), sizeOf(out.found));
      if (await show(out.found, 'whole')) { await pause(reducedMotion() ? 0 : 450); await shrink(out.found, true); } else setBusy(null);
      return;
    }
    setBusy(null);
    headline = bug
      ? { title: out.stopped === 'aborted' ? 'Stopped' : 'This one is hiding', body: `${rate(out.tried, out.ms)}, and none of them exposed the bug. Raise the limit in the settings, or start from another seed.` }
      : { title: `No violation in ${int(out.tried)} seeds`, body: `${rate(out.tried, out.ms)}, and every rule held in every run. That is evidence, not proof. Draw your own faults on the diagram and try to do better.` };
    drawVerdict();
    // Go on from here next time, instead of trying the same seeds again.
    from = String((BigInt(from) + BigInt(out.tried)) % (1n << 64n));
    drawKnobs();
  } catch (e) {
    setBusy(null);
    problem(e);
  }
}

/** How much of the original is left, all dimensions counting alike. */
function left(now: Size, start: Size): number {
  const parts = (['faults', 'ops', 'nodes', 'ms'] as const).filter((k) => start[k] > 0);
  return parts.reduce((sum, k) => sum + now[k] / start[k], 0) / parts.length;
}
/** Size against runs. The search has no known end, so this shows what it gained, not a percentage. */
function drawStairs(points: [number, number][], runs: number, lastWin: number) {
  const x = (r: number) => ((r / Math.max(1, runs)) * 300).toFixed(1), y = (v: number) => (44 - v * 42).toFixed(1);
  let d = `M0 44V${y(points[0]![1])}`;
  for (const [r, v] of points.slice(1)) d += `H${x(r)}V${y(v)}`;
  const svg = $<SVGSVGElement>('stairs'), path = svg.querySelector('path') ?? svg.appendChild(document.createElementNS('http://www.w3.org/2000/svg', 'path'));
  svg.setAttribute('viewBox', '0 0 300 44');
  svg.setAttribute('preserveAspectRatio', 'none');
  path.setAttribute('d', `${d}H300V44Z`);
  $('runs').textContent = runs - lastWin > 800 ? `${int(runs)} runs. Making sure nothing smaller fails.` : `${int(runs)} run${runs === 1 ? '' : 's'}${points.length > 1 ? `, made smaller ${int(points.length - 1)} time${points.length === 2 ? '' : 's'}` : ''}.`;
}

async function shrink(s: Scenario, underWay = false) {
  const engine = engines[0];
  if (!engine || (busy && !underWay)) return;
  stop();
  if (!underWay) abort = new AbortController();
  const original = s;
  found = s; minimal = null; headline = null; selection = null; challenge = null;
  setBusy('shrink');
  let best = s, steps = 0, lastWin = 0;
  const start = sizeOf(original), stairs: [number, number][] = [[0, 1]];
  setStory(null);
  try {
    ledger(sizeOf(original), sizeOf(best));
    drawVerdict();
    await engine.shrinkStart(s);
    let budget = 1;
    for (;;) {
      const t = performance.now(), p = await engine.shrinkStep(budget), spent = performance.now() - t;
      budget = Math.max(1, Math.min(200, Math.round(budget * Math.min(4, 30 / Math.max(1, spent)))));
      if (!same(p.scenario, best)) {
        best = p.scenario;
        ledger(sizeOf(original), sizeOf(best));
        stairs.push([p.runs, left(sizeOf(best), start)]);
        lastWin = p.runs;
        // Every accepted step is drawn on the original time axis, slowly enough to be seen at first.
        await show(best, 'keep');
        // Move in only when the run has become much shorter than the sheet.
        if (tl!.end < (chart.view.t1 - chart.view.t0) * 0.6 || chart.view.t0 > 0) chart.setView({ t0: 0, t1: tl!.end }, true);
        if (!reducedMotion()) await pause(Math.max(0, (steps++ < 30 ? 110 : 16) - (performance.now() - t)));
      }
      drawStairs(stairs, p.runs, lastWin);
      if (p.done || abort.signal.aborted) break;
    }
    minimal = best;
    setBusy(null);
    await show(best, 'keep');
    ledger(sizeOf(original), sizeOf(best));
    if (tl) { chart.setView(tl.focus, true); seek(tl.moment ?? 0); }
  } catch (e) {
    setBusy(null);
    drawVerdict();
    $('body').textContent += e instanceof EngineCrash ? ' Shrinking stopped: a smaller variant made a node panic, which stops the engine.' : ` Shrinking failed: ${message(e)}`;
  }
}

async function sandbox() {
  const engine = engines[0];
  if (!engine || busy) return;
  stop();
  found = minimal = null; selection = null;
  const s = (await findOpening(engine, bug ? [bug] : [], from)).scenario;
  challenge = { runs: 0 };
  headline = bug
    ? { title: 'Your turn: bring the bug out', body: `This cluster runs with “${bugTitle(bug).toLowerCase()}” planted and no faults. Draw some, and see whether a rule breaks.` }
    : { title: 'Your turn: break the correct one', body: 'No bug is planted and no fault is placed. Cut, crash and freeze what you like: every edit runs the whole thing again. If a rule breaks here, you have found a real bug.' };
  past.length = 0;
  await show({ ...s, faults: [], horizon_ms: Math.min(s.horizon_ms, 3000) }, 'whole');
  setTool('partition');
}

// ---- playing --------------------------------------------------------------------------------

function stop() {
  if (!playing) return;
  cancelAnimationFrame(playing);
  playing = 0;
  drawPlay();
}
function play() {
  if (!tl || playing) return;
  if (time >= tl.end) seek(0);
  let last = performance.now(), hold = 0;
  const turns = beats.filter((b) => b.weight !== 'note').length;
  const step = (now: number) => {
    if (!tl) return;
    if (now < hold) { last = now; playing = requestAnimationFrame(step); return; }
    let next = time + ((now - last) * 1000) / speed;
    last = now;
    // At a turning point the picture holds still for as long as its line takes to read.
    const turn = speed > 2 ? nextTurn(beats, time, next) : -1;
    if (turn >= 0) {
      next = beats[turn]!.t;
      hold = now + dwellMs(beats.filter((b) => b.t === next).map((b) => b.text), turns);
    }
    // Pause where it goes wrong: that is what people came to see.
    if (tl.moment !== null && time < tl.moment && next >= tl.moment) { seek(tl.moment); follow(); stop(); return; }
    seek(next);
    follow();
    if (time >= tl.end) { stop(); return; }
    playing = requestAnimationFrame(step);
  };
  playing = requestAnimationFrame(step);
  drawPlay();
}
function drawPlay() {
  const b = $('play');
  b.querySelector('span')!.textContent = playing ? 'Pause' : 'Play';
  b.querySelector('path')!.setAttribute('d', playing ? 'M3.5 2.5h3v11h-3zM9.5 2.5h3v11h-3z' : 'M4 2.5l9 5.5-9 5.5z');
}
function replay() {
  if (!tl) return;
  stop();
  // Fit the story into about ten seconds.
  const span = (tl.moment ?? tl.end) - tl.focus.t0, want = 8_000_000 / Math.max(1, span);
  speed = SPEEDS.reduce((a, b) => (Math.abs(Math.log(b / want)) < Math.abs(Math.log(a / want)) ? b : a));
  $<HTMLSelectElement>('speed').value = String(speed);
  chart.setView(tl.focus, true);
  seek(tl.focus.t0);
  if (matchMedia('(max-width: 860px)').matches) $('chart').scrollIntoView({ block: 'start' });
  play();
}
function step(dir: 1 | -1, major: boolean) {
  if (!tl) return;
  stop();
  const stops = major ? tl.majors : tl.stops, t = dir > 0 ? nextStop(stops, time) : prevStop(stops, time);
  if (t !== null) { seek(t); follow(); }
}
const wholeRun = () => tl && chart.setView({ t0: 0, t1: tl.end }, true);
function goToFailure() { if (tl?.moment !== null && tl) { stop(); chart.setView(tl.focus, true); seek(tl.moment ?? 0); } }

// ---- controls -------------------------------------------------------------------------------

function hint(text: string | null) { $('hint').hidden = !text; $('hint').textContent = text ?? ''; }
const HINTS: Record<ToolKind, string> = {
  crash: 'Drag along a node’s line to crash it for that long. It restarts from its disk.',
  partition: 'Drag a box over the lines to cut off. Those nodes lose contact with the rest for that long.',
  'cut-link': 'Drag from the sender’s line to the receiver’s. Only that direction is cut.',
  pause: 'Drag along a node’s line to freeze it, then wake it as if nothing had happened.',
  'clock-rate': 'Drag along a node’s line to make its clock run at double speed. Change the speed in the list below.',
  slow: 'Drag along a node’s line to delay its messages by 50 ms. Change the delay in the list below.',
};
function setTool(t: ToolKind | null) {
  tool = t;
  chart.setTool(t);
  hint(t ? HINTS[t] : null);
  for (const b of document.querySelectorAll<HTMLElement>('#tools button')) b.setAttribute('aria-pressed', String(b.dataset.kind === t));
}

function pickBug(name: string, rerun = true) {
  if (name !== bug) from = '1';
  bug = name;
  for (const b of document.querySelectorAll<HTMLElement>('#bugs button')) {
    const on = b.dataset.bug === name;
    b.setAttribute('aria-checked', String(on));
    b.tabIndex = on ? 0 : -1;
  }
  $<HTMLSelectElement>('bug-select').value = name;
  drawAbout();
  if (!busy) $('hunt').firstElementChild!.textContent = name ? 'Hunt' : 'Hunt anyway';
  if (rerun && !busy) void invite();
}
/** What the planted bug does and, once it has done its damage, what correct code does instead. */
function drawAbout() {
  const right = bug && report?.violation && !busy ? BUG_STORIES[bug]?.right : undefined;
  const wrong = bug ? (BUG_STORIES[bug]?.wrong ?? describe.get(bug) ?? '') : 'The engine as it should be. Hunt for a violation anyway, or draw faults and try to break it by hand.';
  $('bug-about').replaceChildren(h('span', {}, wrong), ...(right ? [h('b', {}, `Correct: ${right}`)] : []));
}
const describe = new Map<string, string>();

function buildBugs(names: string[]) {
  const all = [...names, ''], label = (n: string) => (n ? bugTitle(n) : 'No bug: correct Raft');
  $('bugs').replaceChildren(...all.map((n) => h('button', { type: 'button', role: 'radio', 'data-bug': n, onclick: () => pickBug(n) }, label(n))));
  $('bug-select').replaceChildren(...all.map((n) => h('option', { value: n }, label(n))));
  $('bugs').addEventListener('keydown', (e) => {
    const dir = { ArrowDown: 1, ArrowRight: 1, ArrowUp: -1, ArrowLeft: -1 }[e.key];
    if (!dir) return;
    e.preventDefault();
    e.stopPropagation();
    pickBug(all[(all.indexOf(bug) + dir + all.length) % all.length]!);
    document.querySelector<HTMLElement>('#bugs [aria-checked="true"]')?.focus();
  });
}

let knobKey = '';
function drawKnobs() {
  const s = current();
  const key = JSON.stringify([s && { ...s, faults: 0 }, from, limit]);
  if (!s || key === knobKey) return;
  knobKey = key;
  const num = (label: string, value: number, min: number, max: number, set: (v: number) => Scenario, step = 1) => h('label', {}, label, h('input', {
    type: 'number', min, max, step, value,
    onchange: (e) => { const el = e.target as HTMLInputElement, v = Number(el.value); if (el.value !== '' && Number.isFinite(v)) edit(set(Math.min(max, Math.max(min, v))), null); },
  }));
  const net = (p: Partial<Scenario['net']>): Scenario => ({ ...s, net: { ...s.net, ...p } });
  const seedField = (label: string, id: string, value: string, set: (v: string) => void) => h('label', { class: 'full' }, label, h('input', {
    type: 'text', id, inputmode: 'numeric', value, onchange: (e) => { const el = e.target as HTMLInputElement, v = el.value.trim(); if (isSeed(v)) set(v); else { el.value = value; } },
  }));
  $('knob-fields').replaceChildren(
    seedField('Seed of this run', 'seed', s.seed, (seed) => edit({ ...s, seed }, null)),
    num('Nodes', s.nodes, 1, 7, (v) => withNodes(s, Math.round(v))),
    num('Clients', s.clients, 0, 16, (v) => ({ ...s, clients: Math.round(v) })),
    num('Ops per client', s.ops_per_client, 0, 500, (v) => ({ ...s, ops_per_client: Math.round(v) })),
    num('Run length, ms', s.horizon_ms, 100, 60_000, (v) => ({ ...s, horizon_ms: Math.round(v) }), 100),
    num('Latency from, ms', s.net.min_us / 1000, 0, 1000, (v) => net({ min_us: Math.round(v * 1000), max_us: Math.max(s.net.max_us, Math.round(v * 1000)) }), 0.1),
    num('Latency to, ms', s.net.max_us / 1000, 0, 1000, (v) => net({ max_us: Math.round(v * 1000), min_us: Math.min(s.net.min_us, Math.round(v * 1000)) }), 0.1),
    num('Messages lost, %', s.net.drop_ppm / 10_000, 0, 100, (v) => net({ drop_ppm: Math.round(v * 10_000) }), 0.1),
    num('Doubled, %', s.net.dup_ppm / 10_000, 0, 100, (v) => net({ dup_ppm: Math.round(v * 10_000) }), 0.1),
    seedField('Hunt from seed', 'from', from, (v) => { from = v; }),
    h('label', { class: 'full' }, 'Give up after', h('select', { id: 'limit', onchange: (e) => { limit = Number((e.target as HTMLSelectElement).value); } },
      ...[1000, 5000, 20_000, 100_000, 1_000_000].map((n) => h('option', { value: n, selected: n === limit }, `${int(n)} seeds`)))),
  );
}

function showTab(name: 'faults' | 'events') {
  for (const n of ['faults', 'events'] as const) {
    const on = n === name, b = $(`tab-${n}`);
    b.setAttribute('aria-selected', String(on));
    b.tabIndex = on ? 0 : -1;
    $(n).hidden = !on;
  }
  if (name === 'events' && tl) events.render(tl, time);
}

function wire() {
  $('hunt').onclick = () => void hunt();
  $('sandbox').onclick = () => void sandbox();
  $('undo').onclick = undo;
  $('zin').onclick = () => chart.zoom(0.6);
  $('zout').onclick = () => chart.zoom(1 / 0.6);
  $('zall').onclick = wholeRun;
  $('zfocus').onclick = goToFailure;
  $('play').onclick = () => (playing ? stop() : play());
  $('back').onclick = (e) => step(-1, e.shiftKey);
  $('fwd').onclick = (e) => step(1, e.shiftKey);
  $<HTMLSelectElement>('bug-select').onchange = (e) => pickBug((e.target as HTMLSelectElement).value);
  $('tools').append(h('span', {}, 'Draw a fault'), ...TOOLS.map((k) => h('button', { type: 'button', 'data-kind': k, 'aria-pressed': 'false', onclick: () => setTool(tool === k ? null : k) }, FAULT_NAMES[k])));
  $('speed').append(...SPEEDS.map((n) => h('option', { value: n, selected: n === speed }, n === 1 ? 'real time' : `1/${n}`)));
  $<HTMLSelectElement>('speed').onchange = (e) => { speed = Number((e.target as HTMLSelectElement).value); };
  $('term-key').append(...Array.from({ length: TERM_COLOURS }, (_, i) => h('i', { style: `background:${termVar(i + 1)}` }, String(i + 1))));
  for (const n of ['faults', 'events'] as const) {
    $(`tab-${n}`).onclick = () => showTab(n);
    $(`tab-${n}`).onkeydown = (e) => { if (e.key === 'ArrowLeft' || e.key === 'ArrowRight') { e.stopPropagation(); const o = n === 'faults' ? 'events' : 'faults'; showTab(o); $(`tab-${o}`).focus(); } };
  }

  $('copy').onclick = async () => {
    const s = asked ?? current();
    if (!s) return;
    const url = location.href.replace(/#.*$/, '') + toHash(s, time), b = $('copy');
    try { await navigator.clipboard.writeText(url); b.textContent = 'Copied'; }
    catch { prompt('Copy this link', url); }
    setTimeout(() => { b.textContent = 'Copy link'; }, 1600);
  };

  const dark = matchMedia('(prefers-color-scheme: dark)'), root = document.documentElement;
  const isDark = () => (root.dataset.theme ? root.dataset.theme === 'dark' : dark.matches);
  const label = () => { $('theme').textContent = isDark() ? 'Light' : 'Dark'; $('theme').setAttribute('aria-label', `Switch to the ${isDark() ? 'light' : 'dark'} theme`); };
  $('theme').onclick = () => { root.dataset.theme = isDark() ? 'light' : 'dark'; };
  new MutationObserver(() => { label(); applyPalette(); }).observe(root, { attributeFilter: ['data-theme'] });
  dark.addEventListener('change', () => { label(); applyPalette(); });
  label();

  document.addEventListener('keydown', (e) => {
    const el = e.target as HTMLElement;
    if (e.key === 'Escape') { if (tool) setTool(null); else select(null); return; }
    if (el.matches('input, select, textarea')) return;
    if ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === 'z') { e.preventDefault(); undo(); return; }
    if (e.ctrlKey || e.metaKey || e.altKey) return;
    const acts: Record<string, () => void> = {
      ArrowLeft: () => step(-1, e.shiftKey), ArrowRight: () => step(1, e.shiftKey), Home: () => { stop(); seek(0); follow(); }, End: () => { stop(); seek(tl?.end ?? 0); follow(); },
      '+': () => chart.zoom(0.6), '=': () => chart.zoom(0.6), '-': () => chart.zoom(1 / 0.6), '0': wholeRun, f: goToFailure, h: () => void hunt(),
    };
    if (selection?.kind === 'fault') { const i = selection.id; acts.Delete = acts.Backspace = () => dropFault(i); }
    // On a focused button, Space already means "press it".
    if (!el.closest('button, a, summary')) acts[' '] = () => (playing ? stop() : play());
    if ((e.key === 'Home' || e.key === 'End') && el === document.body) return;
    const act = acts[e.key.length === 1 ? e.key.toLowerCase() : e.key];
    if (!act) return;
    e.preventDefault();
    act();
  });
  addEventListener('hashchange', () => void openLink().then((was) => { if (!was && !location.hash && !busy) void invite(); }));
}

// ---- start ----------------------------------------------------------------------------------

/** A run to look at while nothing has been hunted yet. */
async function invite() {
  const engine = engines[0], no = ++runNo;
  if (!engine) return;
  stop();
  setTool(null);
  challenge = null;
  found = minimal = null; selection = null; past.length = 0;
  $<HTMLButtonElement>('undo').disabled = true;
  try {
    const chosen = (await findOpening(engine, bug ? [bug] : [], from)).scenario;
    const start = performance.now(), r = await engine.run(chosen), took = performance.now() - start;
    if (no !== runNo || busy) return;
    headline = bug
      ? { title: 'This run went fine. The bug is still in there.', body: `Three machines keep one log, under a few random faults, with one classic mistake in their code: ${bugTitle(bug).toLowerCase()}. It only shows when the timing is unlucky. So try thousands of runs.` }
      : { title: 'This cluster is correct', body: 'No bug is planted here. Hunt through random faults anyway, or draw your own and try to break it.' };
    if (r.violation) headline = null;
    ledger(sizeOf(r.scenario), null);
    present(r, 'whole', took, null);
  } catch (e) { problem(e); }
}

async function openLink(): Promise<boolean> {
  try {
    const link = parseHash(location.hash);
    if (!link) return false;
    if (busy || same(link.scenario, current())) return true;
    headline = null; found = minimal = null; selection = null; challenge = null;
    pickBug(link.scenario.bugs[0] ?? '', false);
    ledger(sizeOf(link.scenario), null);
    await show(link.scenario, 'focus', link.t);
    return true;
  } catch (e) { problem(e); return true; }
}

async function start() {
  const mock = new URLSearchParams(location.search).has('mock');
  $('mock').hidden = !mock;
  wire();
  drawPlay();
  try {
    engines = await startEngines(mock);
    const bugs = await engines[0]!.bugs();
    for (const b of bugs) describe.set(b.name, b.describe);
    buildBugs(bugs.map((b) => b.name));
  } catch (e) { problem(e); return; }
  await Promise.all([400, 600].map((w) => document.fonts.load(`${w} 14px ${FONT}`))).catch(() => {});
  applyPalette();
  setBusy(null);
  pickBug(bug, false);
  if (!(await openLink())) await invite();
  document.documentElement.dataset.ready = 'true';
}
void start();
