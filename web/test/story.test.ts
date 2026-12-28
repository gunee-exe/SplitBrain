import { describe, expect, it } from 'vitest';
import { BUG_STORIES, bugTitle, opText, tell } from '../src/model/story';
import { report, scenario } from './helpers';
import { readFileSync } from 'node:fs';

describe('story', () => {
  it('has a plain-language entry for every bug in the Rust zoo', () => {
    const rs = readFileSync(new URL('../../crates/raft/src/bugs.rs', import.meta.url), 'utf8');
    const names = [...rs.matchAll(/^\s+\w+ = "([a-z-]+)",/gm)].map((m) => m[1]!);
    expect(names.length).toBeGreaterThan(10);
    expect(Object.keys(BUG_STORIES).sort()).toEqual(names.sort());
  });
  it('degrades to the name for a bug it does not know', () => expect(bugTitle('new-bug')).toBe('New bug'));
  it('says plainly when nothing broke, and never calls that a proof', () => {
    const s = tell(report([]));
    expect(s.tone).toBe('ok');
    expect(s.title).toMatch(/nothing broke/i);
  });
  it('admits when the history checker gave up', () => {
    const r = report([]);
    r.stats.lin_unknown = 1;
    expect(tell(r).body).toMatch(/not checked/i);
    expect(tell(r).title).not.toMatch(/nothing broke/i);
  });
  it('treats a failure of the correct engine as our bug', () => {
    const v = { rule: 'election-safety', t: 1, detail: 'd', nodes: [1, 2], ops: [] };
    expect(tell(report([], { violation: v })).body).toMatch(/bug in splitbrain itself/i);
    expect(tell(report([], { violation: v, scenario: scenario({ bugs: ['forget-vote'] }) })).body).not.toMatch(/splitbrain itself/i);
  });
  it('words operations', () => {
    const b = { id: 1, client: 1, key: 'k0', arg: null, expect: null, call: 0, done: 1 };
    expect(opText({ ...b, op: 'get', ret: { value: null } })).toBe('get k0 → nothing');
    expect(opText({ ...b, op: 'get', ret: { value: 'a;' } })).toBe('get k0 → “a;”');
    expect(opText({ ...b, op: 'append', arg: 'x;', ret: 'done' })).toBe('append “x;” to k0 → done');
    expect(opText({ ...b, op: 'cas', expect: 'a', arg: 'b', ret: { swapped: false } })).toBe('cas k0 “a” ⇒ “b” → refused');
    expect(opText({ ...b, op: 'put', arg: 'b', ret: null, done: null })).toBe('put “b” in k0 → no reply');
  });
});
