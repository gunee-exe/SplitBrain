import type { BugInfo, HuntResult, Report, Scenario, ShrinkProgress } from '../types';

export class EngineError extends Error {
  override name = 'EngineError';
}

/** The engine as it is: synchronous. Lives in a worker, or on the main thread as a fallback. */
export interface EngineCore {
  bugs(): BugInfo[];
  generate(seed: string, bugs: string[]): Scenario;
  run(s: Scenario): Report;
  hunt(bugs: string[], from: string, count: number): HuntResult;
  shrinkStart(s: Scenario): void;
  shrinkStep(budget: number): ShrinkProgress;
}

type Async<T> = { [K in keyof T]: T[K] extends (...a: infer A) => infer R ? (...a: A) => Promise<R> : never };

/** The engine as the UI sees it. */
export interface Engine extends Async<EngineCore> {
  /** Where it runs, for the status line. */
  readonly where: 'worker' | 'main thread';
  dispose(): void;
}

export const METHODS = ['bugs', 'generate', 'run', 'hunt', 'shrinkStart', 'shrinkStep'] as const satisfies readonly (keyof EngineCore)[];
export type Method = (typeof METHODS)[number];
