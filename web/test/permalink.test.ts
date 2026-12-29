import { describe, expect, it } from 'vitest';
import { decodeScenario, encodeScenario, parseHash, toHash } from '../src/model/permalink';
import { scenario } from './helpers';

const b64 = (s: string) => Buffer.from(s, 'utf8').toString('base64url');

describe('permalink', () => {
  it('round-trips a whole scenario, with the largest u64 seed intact', () => {
    const s = scenario({
      seed: '18446744073709551615', bugs: ['stale-read'],
      faults: [{ at_us: 1, dur_us: 2, kind: 'partition', group: [1, 2] }, { at_us: 5, dur_us: 6, kind: 'clock-rate', node: 2, permille: 1500 }],
    });
    const enc = encodeScenario(s);
    expect(enc).toMatch(/^[A-Za-z0-9_-]+$/);
    expect(decodeScenario(enc)).toEqual(s);
  });
  it('is base64url of the plain scenario JSON, as the CLI reads and writes it', () => {
    const s = scenario();
    expect(JSON.parse(Buffer.from(encodeScenario(s), 'base64url').toString('utf8'))).toEqual(s);
    expect(decodeScenario(b64(JSON.stringify(s)))).toEqual(s);
  });
  it('rescues a numeric seed without losing digits', () => {
    const json = JSON.stringify(scenario()).replace('"seed":"1"', '"seed": 18446744073709551614');
    expect(decodeScenario(b64(json)).seed).toBe('18446744073709551614');
  });
  it('rejects junk with a readable reason', () => {
    expect(() => decodeScenario('%%%')).toThrow(/link/i);
    expect(() => decodeScenario(b64('{"seed":"1"}'))).toThrow(/nodes/);
    expect(() => decodeScenario(b64(JSON.stringify(scenario({ seed: '18446744073709551616' }))))).toThrow(/seed/);
    expect(() => decodeScenario(b64(JSON.stringify(scenario({ seed: '-1' }))))).toThrow(/seed/);
    expect(() => decodeScenario(b64(JSON.stringify(scenario({ nodes: 40 }))))).toThrow(/nodes/);
    const bad = { ...scenario(), faults: [{ at_us: 0, dur_us: 1, kind: 'meteor' }] };
    expect(() => decodeScenario(b64(JSON.stringify(bad)))).toThrow(/meteor/);
    const noNode = { ...scenario(), faults: [{ at_us: 0, dur_us: 1, kind: 'crash' }] };
    expect(() => decodeScenario(b64(JSON.stringify(noNode)))).toThrow(/node/);
  });
  it('carries the playhead beside the scenario', () => {
    const h = toHash(scenario(), 1234.6);
    expect(h.startsWith('#s=')).toBe(true);
    expect(parseHash(h)).toEqual({ scenario: scenario(), t: 1235 });
    expect(parseHash('')).toBeNull();
    expect(parseHash('#how')).toBeNull();
  });
});
