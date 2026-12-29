import type { BugInfo, HuntResult, Report, Scenario, ShrinkProgress, Story } from '../types';
import { EngineCrash, EngineError, type EngineCore } from './core';

type Call = (ptr: number, len: number) => number;

/** Raw C ABI of crates/wasm. */
export interface SbExports {
  memory: WebAssembly.Memory;
  sb_alloc(len: number): number;
  sb_free(ptr: number, len: number): void;
  sb_generate: Call; sb_run: Call; sb_account: Call; sb_hunt: Call; sb_shrink_start: Call; sb_shrink_step: Call; sb_bugs: Call;
}
type Fn = Exclude<keyof SbExports, 'memory' | 'sb_alloc' | 'sb_free'>;

/** Calls take (ptr, len) of UTF-8 JSON, owned by us, and return a [u32 len][JSON] buffer we must free. */
export class WasmCore implements EngineCore {
  private x: SbExports | null = null;
  constructor(private readonly instantiate: () => SbExports) {}

  static fromBytes(bytes: BufferSource): WasmCore {
    const module = new WebAssembly.Module(bytes);
    return new WasmCore(() => new WebAssembly.Instance(module, {}).exports as unknown as SbExports);
  }

  private call(fn: Fn, input: unknown): unknown {
    const x = (this.x ??= this.instantiate());
    const bytes = input === undefined ? new Uint8Array(0) : new TextEncoder().encode(JSON.stringify(input));
    let text: string;
    try {
      const inPtr = x.sb_alloc(bytes.length) >>> 0;
      new Uint8Array(x.memory.buffer).set(bytes, inPtr);
      const out = x[fn](inPtr, bytes.length) >>> 0;
      // `memory.buffer` is read again here: the call may have grown and so detached it.
      const len = new DataView(x.memory.buffer).getUint32(out, true);
      text = new TextDecoder().decode(new Uint8Array(x.memory.buffer, out + 4, len));
      x.sb_free(out, 4 + len);
      x.sb_free(inPtr, bytes.length);
    } catch (e) {
      this.x = null; // after a trap the instance's state cannot be trusted
      throw new EngineCrash(`${fn}: ${e instanceof Error ? e.message : String(e)}`);
    }
    const value: unknown = JSON.parse(text);
    if (typeof value === 'object' && value !== null && 'error' in value) throw new EngineError(String(value.error));
    return value;
  }

  bugs() { return this.call('sb_bugs', undefined) as BugInfo[]; }
  generate(seed: string, bugs: string[]) { return this.call('sb_generate', { seed, bugs }) as Scenario; }
  run(s: Scenario) { return this.call('sb_run', s) as Report; }
  account(s: Scenario) { return this.call('sb_account', s) as Story; }
  hunt(bugs: string[], from: string, count: number): HuntResult {
    const r = this.call('sb_hunt', { bugs, from, count }) as Partial<HuntResult>;
    return { tried: r.tried ?? count, found: r.found ?? null, rule: r.rule ?? null };
  }
  shrinkStart(scenario: Scenario) { this.call('sb_shrink_start', { scenario }); }
  shrinkStep(budget: number) { return this.call('sb_shrink_step', { budget }) as ShrinkProgress; }
}
