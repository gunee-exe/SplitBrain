import type { EngineCore, Method } from './core';
import { MockCore } from './mock';
import { WasmCore } from './wasm';

export type Init = { init: 'mock' } | { init: 'wasm'; bytes: ArrayBuffer };
export interface Request { id: number; method: Method; args: unknown[] }
export type Reply = { id: number; value: unknown } | { id: number; error: string };

export const makeCore = (i: Init): EngineCore => (i.init === 'mock' ? new MockCore() : WasmCore.fromBytes(i.bytes));
