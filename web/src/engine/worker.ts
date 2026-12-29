import { EngineCrash, METHODS, type EngineCore } from './core';
import { makeCore, type Init, type Reply, type Request } from './protocol';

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
    self.postMessage({ id, error: err instanceof Error ? err.message : String(err), crash: err instanceof EngineCrash } satisfies Reply);
  }
};
