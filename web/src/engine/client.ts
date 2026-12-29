import inlineWasm from 'virtual:wasm';
import type { BugInfo, HuntResult, Report, Scenario, ShrinkProgress, Story } from '../types';
import { EngineCrash, EngineError, type Engine, type EngineCore, type Method } from './core';
import { makeCore, type Init, type Reply } from './protocol';
import EngineWorker from './worker?worker&inline';

/** Forwards every method to `call`; the two hosts differ only in how they do that. */
abstract class Remote implements Engine {
  abstract readonly where: 'worker' | 'main thread';
  protected abstract call(method: Method, args: unknown[]): Promise<unknown>;
  abstract dispose(): void;
  bugs() { return this.call('bugs', []) as Promise<BugInfo[]>; }
  generate(seed: string, bugs: string[]) { return this.call('generate', [seed, bugs]) as Promise<Scenario>; }
  run(s: Scenario) { return this.call('run', [s]) as Promise<Report>; }
  account(s: Scenario) { return this.call('account', [s]) as Promise<Story>; }
  hunt(bugs: string[], from: string, count: number) { return this.call('hunt', [bugs, from, count]) as Promise<HuntResult>; }
  shrinkStart(s: Scenario) { return this.call('shrinkStart', [s]) as Promise<void>; }
  shrinkStep(budget: number) { return this.call('shrinkStep', [budget]) as Promise<ShrinkProgress>; }
}

class WorkerEngine extends Remote {
  readonly where = 'worker';
  private readonly waiting = new Map<number, { ok: (v: unknown) => void; fail: (e: Error) => void }>();
  private ids = 1;
  private constructor(private readonly worker: Worker) {
    super();
    worker.onmessage = (e: MessageEvent<Reply>) => {
      const p = this.waiting.get(e.data.id);
      this.waiting.delete(e.data.id);
      if ('error' in e.data) p?.fail(new (e.data.crash ? EngineCrash : EngineError)(e.data.error)); else p?.ok(e.data.value);
    };
    worker.onerror = (e) => this.failAll(new EngineError(e.message || 'The worker stopped.'));
  }
  private failAll(e: Error) {
    const all = [...this.waiting.values()];
    this.waiting.clear(); // first: a handler may dispose of this engine, which ends up here again
    for (const p of all) p.fail(e);
  }

  /** Rejects when workers are blocked; some browsers only report that by staying silent. */
  static start(init: Init): Promise<WorkerEngine> {
    const engine = new WorkerEngine(new EngineWorker());
    return new Promise((ok, fail) => {
      const timer = setTimeout(() => { engine.dispose(); fail(new Error('worker did not start')); }, 5000);
      engine.waiting.set(0, {
        ok: () => { clearTimeout(timer); ok(engine); },
        fail: (e) => { clearTimeout(timer); engine.dispose(); fail(e); },
      });
      engine.worker.postMessage(init);
    });
  }
  protected call(method: Method, args: unknown[]) {
    return new Promise<unknown>((ok, fail) => {
      const id = this.ids++;
      this.waiting.set(id, { ok, fail });
      this.worker.postMessage({ id, method, args });
    });
  }
  dispose() { this.worker.terminate(); this.failAll(new EngineError('The engine was stopped.')); }
}

/** Runs on the page itself, giving the browser a turn before each call. */
class LocalEngine extends Remote {
  readonly where = 'main thread';
  constructor(private readonly core: EngineCore) { super(); }
  protected async call(method: Method, args: unknown[]) {
    await new Promise((r) => setTimeout(r));
    return (this.core[method] as (...a: unknown[]) => unknown)(...args);
  }
  dispose() {}
}

async function wasmBytes(): Promise<ArrayBuffer> {
  if (inlineWasm !== null) return Uint8Array.from(atob(inlineWasm), (c) => c.charCodeAt(0)).buffer;
  const r = await fetch('./splitbrain.wasm').catch(() => null);
  const bytes = r?.ok ? await r.arrayBuffer() : null;
  // Dev servers answer a missing file with index.html, so look at the magic number.
  if (!bytes || new DataView(bytes).getUint32(0) !== 0x0061736d) throw new EngineError('The simulation engine (splitbrain.wasm) is not part of this build.');
  return bytes;
}

/** Several engines, so a hunt can use several cores. The first also serves runs and shrinks. */
export async function startEngines(mock: boolean): Promise<Engine[]> {
  const init: Init = mock ? { init: 'mock' } : { init: 'wasm', bytes: await wasmBytes() };
  const n = Math.min(8, Math.max(1, (navigator.hardwareConcurrency || 2) - 1));
  try {
    const first = await WorkerEngine.start(init);
    const rest = await Promise.allSettled(Array.from({ length: n - 1 }, () => WorkerEngine.start(init)));
    return [first, ...rest.flatMap((r) => (r.status === 'fulfilled' ? [r.value] : []))];
  } catch {
    return [new LocalEngine(makeCore(init))];
  }
}
