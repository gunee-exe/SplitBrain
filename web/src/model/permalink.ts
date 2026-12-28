import type { Scenario } from '../types';

const bytesToB64 = (b: Uint8Array) => {
  let s = '';
  for (const x of b) s += String.fromCharCode(x);
  return btoa(s).replace(/\+/g, '-').replace(/\//g, '_').replace(/=+$/, '');
};

export const encodeScenario = (s: Scenario): string => bytesToB64(new TextEncoder().encode(JSON.stringify(s)));

const U64_MAX = 18446744073709551615n;
export const isSeed = (s: string) => /^\d{1,20}$/.test(s) && BigInt(s) <= U64_MAX;

type Obj = Record<string, unknown>;
const isObj = (x: unknown): x is Obj => typeof x === 'object' && x !== null && !Array.isArray(x);

function int(o: Obj, key: string, min: number, max: number, where = ''): void {
  const v = o[key];
  if (typeof v !== 'number' || !Number.isInteger(v) || v < min || v > max) {
    throw new Error(`This link has a bad value for “${where}${key}” (${JSON.stringify(v)}).`);
  }
}

const U32 = 4294967295;
const NODE_FIELDS: Record<string, string[]> = {
  crash: ['node'], pause: ['node'], 'cut-link': ['from', 'to'], 'clock-rate': ['node'], slow: ['node'],
  'add-node': ['node'], 'remove-node': ['node'],
};

/** Links come from strangers: check everything the UI relies on; the engine checks the rest. */
export function validateScenario(x: unknown): Scenario {
  if (!isObj(x)) throw new Error('This link does not hold a scenario.');
  if (typeof x.seed !== 'string' || !isSeed(x.seed)) throw new Error('This link has a bad seed.');
  int(x, 'nodes', 1, 7);
  int(x, 'clients', 0, 64);
  int(x, 'ops_per_client', 0, 65535);
  int(x, 'keys', 1, 255);
  int(x, 'horizon_ms', 1, 600_000);
  int(x, 'snapshot_every', 0, Number.MAX_SAFE_INTEGER);
  for (const [k, fields] of [['net', ['min_us', 'max_us', 'drop_ppm', 'dup_ppm']], ['disk', ['min_us', 'max_us']]] as const) {
    const o = x[k];
    if (!isObj(o)) throw new Error(`This link is missing “${k}”.`);
    for (const f of fields) int(o, f, 0, U32, `${k}.`);
  }
  if (!Array.isArray(x.bugs) || !x.bugs.every((b) => typeof b === 'string')) throw new Error('This link has a bad bug list.');
  if (!Array.isArray(x.faults)) throw new Error('This link has a bad fault list.');
  for (const f of x.faults as unknown[]) {
    if (!isObj(f)) throw new Error('This link has a bad fault.');
    int(f, 'at_us', 0, Number.MAX_SAFE_INTEGER, 'fault.');
    int(f, 'dur_us', 0, Number.MAX_SAFE_INTEGER, 'fault.');
    if (f.kind === 'partition') {
      if (!Array.isArray(f.group) || !f.group.every((n) => Number.isInteger(n) && n >= 1 && n <= 255)) throw new Error('This link has a bad partition.');
      continue;
    }
    const need = typeof f.kind === 'string' && Object.hasOwn(NODE_FIELDS, f.kind) ? NODE_FIELDS[f.kind] : undefined;
    if (!need) throw new Error(`This link has an unknown fault “${String(f.kind)}”.`);
    for (const k of need) int(f, k, 1, 255, 'fault.');
    if (f.kind === 'clock-rate') int(f, 'permille', 0, U32, 'fault.');
    if (f.kind === 'slow') int(f, 'extra_us', 0, U32, 'fault.');
  }
  return x as unknown as Scenario;
}

export function decodeScenario(payload: string): Scenario {
  let json: unknown;
  try {
    const bin = atob(payload.replace(/-/g, '+').replace(/_/g, '/'));
    const text = new TextDecoder('utf-8', { fatal: true }).decode(Uint8Array.from(bin, (c) => c.charCodeAt(0)));
    // JSON.parse would round a bare u64, so quote it first.
    json = JSON.parse(text.replace(/"seed"\s*:\s*(\d+)/, '"seed":"$1"'));
  } catch {
    throw new Error('This link is damaged: it does not decode to a scenario.');
  }
  return validateScenario(json);
}

export const toHash = (s: Scenario, t?: number) => `#s=${encodeScenario(s)}${t === undefined ? '' : `&t=${Math.round(t)}`}`;

/** Null when the hash is not a permalink; throws when it is a broken one. */
export function parseHash(hash: string): { scenario: Scenario; t: number | null } | null {
  const p = new URLSearchParams(hash.replace(/^#/, ''));
  const s = p.get('s');
  if (!s) return null;
  const t = Number(p.get('t') ?? NaN);
  return { scenario: decodeScenario(s), t: Number.isFinite(t) ? t : null };
}
