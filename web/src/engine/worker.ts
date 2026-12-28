import { METHODS, type EngineCore, type Method } from './core';
import { MockCore } from './mock';
import { WasmCore } from './wasm';

export type Init = { init: 'mock' } | { init: 'wasm'; bytes: ArrayBuffer };
export interface Request { id: number; method: Method; args: unknown[] }
export type Reply = { id: number; value: unknown } | { id: number; error: string };

export const makeCore = (i: Init): EngineCore => (i.init === 'mock' ? new MockCore() : WasmCore.fromBytes(i.bytes));

/** True only inside a worker; this module is also imported by the page for `makeCore`. */
if (typeof WorkerGlobalScope !== 'undefined' && self instanceof WorkerGlobalScope) {
  let core: EngineCore | null = null;
  self.onmessage = (e: MessageEvent<Init | Request>) => {
    const m = e.data;
    const id = 'init' in m ? 0 : m.id;
    try {
      let value: unknown = null;
      if ('init' in m) core = makeCore(m);
      else if (core && METHODS.includes(m.method)) value = (core[m.method] as (...a: unknown[]) => unknown)(...m.args);
      self.postMessage({ id, value } satisfies Reply);
    } catch (err) {
      self.postMessage({ id, error: err instanceof Error ? err.message : String(err) } satisfies Reply);
    }
  };
}
