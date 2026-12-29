// Checks that the browser's simulator is the native one: the same scenarios must give the
// same reports, byte for byte, and hunts and shrinks must end in the same place.
// Also measures how fast the module is compared with the native build.
//
//   scripts/build-wasm.sh && cargo build --release -p sb-explore && node scripts/wasm-parity.mjs
import { execFileSync, spawnSync } from 'node:child_process';
import { readFileSync } from 'node:fs';
import { fileURLToPath } from 'node:url';

const root = fileURLToPath(new URL('..', import.meta.url));
const cli = `${process.env.CARGO_TARGET_DIR ?? `${root}/target`}/release/splitbrain`;
const module = new WebAssembly.Module(readFileSync(`${root}/web/public/splitbrain.wasm`));
if (WebAssembly.Module.imports(module).length) throw new Error('the module must not need imports');
const x = new WebAssembly.Instance(module, {}).exports;

/** Raw bytes of the answer, so that nothing is lost in a round trip through JSON.parse. */
function wasm(fn, input) {
  const bytes = new TextEncoder().encode(typeof input === 'string' ? input : JSON.stringify(input));
  const ptr = x.sb_alloc(bytes.length) >>> 0;
  new Uint8Array(x.memory.buffer).set(bytes, ptr);
  const out = x[fn](ptr, bytes.length) >>> 0;
  const len = new DataView(x.memory.buffer).getUint32(out, true);
  const text = new TextDecoder().decode(new Uint8Array(x.memory.buffer, out + 4, len));
  x.sb_free(out, 4 + len);
  x.sb_free(ptr, bytes.length);
  return text;
}

/** Standard output of the CLI, which exits with 1 when it reports a violation. */
function native(...args) {
  const r = spawnSync(cli, args, { encoding: 'utf8', maxBuffer: 1 << 28 });
  if (r.error) throw r.error;
  if (r.status !== 0 && r.status !== 1) throw new Error(`splitbrain ${args.join(' ')}: ${r.stderr}`);
  return r.stdout.replace(/\n$/, '');
}

function same(what, a, b) {
  if (a === b) return;
  let i = 0;
  while (a[i] === b[i]) i++;
  const around = (s) => JSON.stringify(s.slice(Math.max(0, i - 80), i + 80));
  console.error(`${what} differs at byte ${i}\n  native ${around(a)}\n  wasm   ${around(b)}`);
  process.exit(1);
}

const bugs = JSON.parse(wasm('sb_bugs', '')).map((b) => b.name);
const variants = [[], ...bugs.map((b) => [b]), bugs];
const SEEDS = 25;
let runs = 0;
let bytes = 0;
const broken = {};
for (const [i, variant] of variants.entries()) {
  for (let k = 0; k < SEEDS; k++) {
    // Both ends of the seed range: large seeds are where 32-bit slips would show.
    const seed = String(k % 5 ? BigInt(i * SEEDS + k) : (1n << 64n) - BigInt(1 + i * SEEDS + k));
    const flags = variant.flatMap((b) => ['--bug', b]);
    const expected = native('run', '--seed', seed, ...flags, '--json');
    const actual = wasm('sb_run', wasm('sb_generate', { seed, bugs: variant }));
    const name = `seed ${seed} with [${variant}]`;
    const [a, b] = [expected, actual].map((t) => JSON.parse(t));
    same(`hash of ${name}`, a.hash, b.hash);
    same(`verdict on ${name}`, JSON.stringify(a.violation), JSON.stringify(b.violation));
    same(`report on ${name}`, expected, actual);
    runs++;
    bytes += expected.length;
    const rule = a.violation?.rule ?? 'none';
    broken[rule] = (broken[rule] ?? 0) + 1;
  }
}
console.log(`${runs} reports identical (${(bytes / 1e6).toFixed(1)} MB); rules broken:`, broken);

// The hashes the simulator's own tests pin. Only those of runs without a bug: the module stops
// at the first violation, whereas the pinned runs carry on.
const pinned = readFileSync(`${root}/crates/sim/tests/golden.rs`, 'utf8')
  .matchAll(/^ +\((\d+), "", 0x([0-9a-f]{16}), \d+\),$/gm);
let golden = 0;
for (const [, seed, hash] of pinned) {
  const report = wasm('sb_run', wasm('sb_generate', { seed, bugs: [] }));
  same(`golden hash of seed ${seed}`, hash, JSON.parse(report).hash);
  golden++;
}
if (!golden) throw new Error('found no golden hashes');
console.log(`${golden} golden hashes reproduced`);

for (const bug of ['skip-fsync', 'vote-stale-log', 'no-dedup']) {
  const expected = JSON.parse(native('hunt', '--bug', bug, '--threads', '2', '--json'));
  const { found, rule } = JSON.parse(wasm('sb_hunt', { bugs: [bug], from: '0', count: 100_000 }));
  same(`hunt for ${bug}`, JSON.stringify([expected.found, expected.rule]), JSON.stringify([found, rule]));
  wasm('sb_shrink_start', { scenario: found });
  let step;
  do step = JSON.parse(wasm('sb_shrink_step', { budget: 100 })); while (!step.done);
  same(`shrunk ${bug}`, JSON.stringify([expected.shrunk, expected.shrink_runs]), JSON.stringify([step.scenario, step.runs]));
}
console.log('hunts and shrinks identical');

const COUNT = 2_000;
const [{ runs_per_s }] = JSON.parse(execFileSync(cli, ['bench', '--seeds', COUNT, '--threads', '1', '--json']));
wasm('sb_hunt', { bugs: [], from: '0', count: 200 }); // lets the engine finish compiling
const started = performance.now();
wasm('sb_hunt', { bugs: [], from: '0', count: COUNT });
const rate = COUNT / ((performance.now() - started) / 1000);
console.log(`speed: ${rate.toFixed(0)} runs/s, ${((100 * rate) / runs_per_s).toFixed(0)}% of native (${runs_per_s.toFixed(0)}/s, one thread)`);
