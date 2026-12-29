/** The JSON contract with the Rust engine. Mirrors docs/DESIGN.md ("Report JSON", "sim", "wasm"). */

export type FaultKind =
  | { kind: 'crash'; node: number }
  | { kind: 'partition'; group: number[] }
  | { kind: 'cut-link'; from: number; to: number }
  | { kind: 'pause'; node: number }
  | { kind: 'clock-rate'; node: number; permille: number }
  | { kind: 'slow'; node: number; extra_us: number }
  | { kind: 'add-node'; node: number }
  | { kind: 'remove-node'; node: number };

export type Fault = { at_us: number; dur_us: number } & FaultKind;

export interface Scenario {
  /** u64 as a decimal string: a JS number would lose precision. */
  seed: string;
  nodes: number;
  clients: number;
  ops_per_client: number;
  keys: number;
  horizon_ms: number;
  net: { min_us: number; max_us: number; drop_ppm: number; dup_ppm: number };
  disk: { min_us: number; max_us: number };
  snapshot_every: number;
  bugs: string[];
  faults: Fault[];
}

export interface Violation {
  rule: string;
  t: number;
  detail: string;
  nodes: number[];
  ops: number[];
}

export interface Stats {
  events: number; messages: number; dropped: number; elections: number; crashes: number;
  fsyncs: number; ops_ok: number; ops_total: number; end_us: number;
  /** 1 if the linearizability checker ran out of budget, so the history was not verified. */
  lin_unknown?: number;
}

export type OpResult = 'done' | { value: string | null } | { swapped: boolean } | null;

export interface HistoryOp {
  id: number; client: number; op: string; key: string;
  arg: string | null; expect: string | null;
  call: number; done: number | null; ret: OpResult;
}

export type Role = 'follower' | 'pre-candidate' | 'candidate' | 'leader';
export type LogEntry = [term: number, label: string];

export interface NodeDelta {
  t: number; k: 'node'; n: number; up: boolean; role: Role; term: number; vote: number | null;
  commit: number; applied: number; snap: number; voters: number[];
  log?: { from: number; entries: LogEntry[] };
}

export type TraceEvent =
  | NodeDelta
  | { t: number; k: 'send'; id: number; from: number; to: number; type: string; term: number; info: string; arrive: number | null }
  | { t: number; k: 'recv'; id: number }
  | { t: number; k: 'drop'; id: number; why: string }
  | { t: number; k: 'fault'; i: number; on: boolean }
  | { t: number; k: 'invoke'; op: number; client: number; to: number }
  | { t: number; k: 'return'; op: number }
  | { t: number; k: 'violation'; rule: string };

export interface Report {
  scenario: Scenario;
  hash: string;
  violation: Violation | null;
  stats: Stats;
  history: HistoryOp[];
  trace: TraceEvent[];
}

export type Weight = 'note' | 'turn' | 'broken';
/** One line of the run retold, from `sb_account`. */
export interface Beat { t: number; text: string; kind: string; weight: Weight; nodes: number[]; op: number | null }
export interface Story { setting: string; beats: Beat[] }

export interface BugInfo { name: string; describe: string }
export interface HuntResult { tried: number; found: Scenario | null; rule: string | null }
export interface ShrinkProgress { done: boolean; scenario: Scenario; runs: number; size?: unknown }
