// Checks the web page's permalink codec against the vector the Rust codec is tested with.
//
//   node scripts/permalink-compat.mjs     (Node 22.18 or later, which runs TypeScript directly)
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { decodeScenario, encodeScenario } from '../web/src/model/permalink.ts';

const golden = new URL('../crates/explore/tests/golden/permalink.json', import.meta.url);
const { scenario, payload } = JSON.parse(readFileSync(golden, 'utf8'));
assert.equal(encodeScenario(scenario), payload);
assert.deepEqual(decodeScenario(payload), scenario);
console.log('the web page reads and writes the same links as the command line');
