import { describe, expect, it } from 'vitest';
import { EngineCrash, EngineError } from '../src/engine/core';
import { WasmCore, type SbExports } from '../src/engine/wasm';
import { scenario } from './helpers';

/** A pretend wasm module: bump allocator over a real WebAssembly.Memory that may grow mid-call. */
function fakeWasm(reply: (fn: string, input: unknown) => unknown, opts: { grow?: boolean } = {}) {
  const memory = new WebAssembly.Memory({ initial: 1 });
  let top = 16;
  const live = new Map<number, number>();
  const calls: { fn: string; input: unknown }[] = [];
  const alloc = (len: number) => {
    if (top + len > memory.buffer.byteLength) memory.grow(Math.ceil((top + len - memory.buffer.byteLength) / 65536) + 1);
    const p = top; top += len + (8 - (len % 8)); live.set(p, len); return p;
  };
  const call = (fn: string) => (ptr: number, len: number) => {
    const text = new TextDecoder().decode(new Uint8Array(memory.buffer, ptr, len));
    const input: unknown = text ? JSON.parse(text) : null;
    calls.push({ fn, input });
    if (opts.grow) memory.grow(1); // detaches every view the caller made before
    const out = new TextEncoder().encode(JSON.stringify(reply(fn, input)));
    const p = alloc(4 + out.length);
    new DataView(memory.buffer).setUint32(p, out.length, true);
    new Uint8Array(memory.buffer).set(out, p + 4);
    return p;
  };
  const exports = {
    memory, sb_alloc: alloc,
    sb_free: (p: number, len: number) => { if (live.get(p) !== len) throw new Error(`bad free ${p} ${len}`); live.delete(p); },
    ...Object.fromEntries(['sb_generate', 'sb_run', 'sb_account', 'sb_hunt', 'sb_shrink_start', 'sb_shrink_step', 'sb_bugs'].map((f) => [f, call(f)])),
  } as unknown as SbExports;
  return { exports, live, calls };
}

describe('WasmCore marshalling', () => {
  it('sends UTF-8 JSON, reads the length-prefixed answer, frees both buffers', () => {
    const w = fakeWasm((_f, i) => ({ ...scenario(), echo: i }));
    const got = new WasmCore(() => w.exports).generate('18446744073709551615', ['stale-read']);
    expect(w.calls).toEqual([{ fn: 'sb_generate', input: { seed: '18446744073709551615', bugs: ['stale-read'] } }]);
    expect(got.nodes).toBe(3);
    expect(w.live.size).toBe(0);
  });
  it('survives memory growth during the call and non-ASCII text', () => {
    const w = fakeWasm(() => [{ name: 'x', describe: 'naïve → 分裂 🧠' }], { grow: true });
    expect(new WasmCore(() => w.exports).bugs()[0]!.describe).toBe('naïve → 分裂 🧠');
  });
  it('handles an answer larger than the initial memory', () => {
    const w = fakeWasm(() => [{ name: 'x', describe: 'y'.repeat(200_000) }]);
    expect(new WasmCore(() => w.exports).bugs()[0]!.describe).toHaveLength(200_000);
  });
  it('maps every call to its export with the documented argument shape', () => {
    const w = fakeWasm((f) => (f === 'sb_hunt' ? { tried: 5, found: null } : { done: true, scenario: scenario(), runs: 1 }));
    const c = new WasmCore(() => w.exports);
    expect(c.hunt(['a'], '7', 5)).toEqual({ tried: 5, found: null, rule: null });
    c.run(scenario());
    c.account(scenario());
    c.shrinkStart(scenario());
    c.shrinkStep(3);
    expect(w.calls).toEqual([
      { fn: 'sb_hunt', input: { bugs: ['a'], from: '7', count: 5 } },
      { fn: 'sb_run', input: scenario() },
      { fn: 'sb_account', input: scenario() },
      { fn: 'sb_shrink_start', input: { scenario: scenario() } },
      { fn: 'sb_shrink_step', input: { budget: 3 } },
    ]);
  });
  it('turns {"error"} into an exception and still frees', () => {
    const w = fakeWasm(() => ({ error: 'bad scenario' }));
    expect(() => new WasmCore(() => w.exports).run(scenario())).toThrow(new EngineError('bad scenario'));
    expect(w.live.size).toBe(0);
  });
  it('starts a fresh instance after a trap, since the old one may be corrupt', () => {
    let made = 0;
    const core = new WasmCore(() => {
      const w = fakeWasm(() => [{ name: 'ok', describe: '' }]);
      if (made++ === 0) w.exports.sb_bugs = () => { throw new WebAssembly.RuntimeError('unreachable'); };
      return w.exports;
    });
    expect(() => core.bugs()).toThrow(EngineCrash);
    expect(core.bugs()[0]!.name).toBe('ok');
    expect(made).toBe(2);
  });
});
