import type { HistoryOp, Report } from '../types';

export interface BugStory { title: string; wrong: string; right: string }

/** One entry per variant of `Bug` in crates/raft/src/bugs.rs (a test keeps them in step). */
export const BUG_STORIES: Record<string, BugStory> = {
  'commit-prior-term': {
    title: 'Commit from an old term',
    wrong: 'A new leader counts copies of an entry from an earlier term and calls it committed. Another node can still win an election and overwrite it. This is Figure 8 of the Raft paper.',
    right: 'Only entries from the leader’s own term are committed by counting; older ones commit along with them.',
  },
  'forget-vote': {
    title: 'Forget the vote',
    wrong: 'A node does not save who it voted for. After a restart it can vote again in the same term, for somebody else.',
    right: 'The term and the vote reach the disk before the vote reply leaves the machine.',
  },
  'skip-fsync': {
    title: 'Skip the fsync',
    wrong: 'A node acknowledges entries that are only in the operating system’s cache. A crash then erases data that others already counted on.',
    right: 'Wait for fsync, then send the messages that depend on it.',
  },
  'vote-stale-log': {
    title: 'Vote for a stale log',
    wrong: 'Voters do not compare logs, so a node that missed committed entries can win and overwrite them.',
    right: 'Refuse the vote unless the candidate’s log is at least as up to date as your own.',
  },
  'truncate-always': {
    title: 'Truncate on every append',
    wrong: 'A follower cuts its log at every append, so an old, delayed message can erase newer entries it has already acknowledged.',
    right: 'Truncate only where an existing entry really conflicts with the new one.',
  },
  'quorum-off-by-one': {
    title: 'Off-by-one quorum',
    wrong: 'One vote too few counts as a majority, so two halves of the cluster can each decide on their own.',
    right: 'A majority is ⌊n/2⌋ + 1. Any two majorities share at least one node.',
  },
  'optimistic-match': {
    title: 'Trust what was sent',
    wrong: 'The leader counts an entry as replicated once it is sent, not once it is acknowledged. A lost message becomes a lost commit.',
    right: 'Advance the match index only from a follower’s successful reply.',
  },
  'stale-read': {
    title: 'Stale read',
    wrong: 'A leader answers reads from its own memory without checking that it still leads. Cut off by a partition, it keeps serving the past.',
    right: 'Confirm leadership with a majority after the read arrives (ReadIndex), then answer.',
  },
  'lease-read': {
    title: 'Trust the clock',
    wrong: 'The leader serves reads until its lease runs out on its own clock. If that clock runs slow, the lease outlives its leadership.',
    right: 'Do not rest safety on clocks agreeing: confirm leadership with a majority.',
  },
  'read-before-noop': {
    title: 'Read too early',
    wrong: 'A new leader serves reads before it knows how far the previous leader had committed, so it can miss acknowledged writes.',
    right: 'Commit a no-op in the new term first, then serve reads.',
  },
  'no-dedup': {
    title: 'No deduplication',
    wrong: 'A reply gets lost, the client retries, and the same command is applied twice.',
    right: 'Remember each client’s last sequence number and answer repeats from that memory.',
  },
  'snapshot-drops-sessions': {
    title: 'Snapshot without sessions',
    wrong: 'Snapshots leave out the table that recognises retries. A node restored from one applies a repeated command again.',
    right: 'The session table is part of the replicated state, so it belongs in the snapshot.',
  },
  'accept-torn-writes': {
    title: 'Accept torn writes',
    wrong: 'After a crash, recovery ignores checksums and loads a half-written record as if it were real.',
    right: 'Stop at the first record whose checksum does not match and cut off the tail.',
  },
  'early-reconfig': {
    title: 'Reconfigure too early',
    wrong: 'A new leader changes the membership before committing in its own term. Two different majorities can then exist that share no node.',
    right: 'Commit an entry in the current term before starting a membership change.',
  },
};

export const bugTitle = (name: string) => BUG_STORIES[name]?.title ?? (name.charAt(0).toUpperCase() + name.slice(1)).replace(/-/g, ' ');

const RULES: Record<string, { title: string; body: string }> = {
  'election-safety': { title: 'Two leaders in one term', body: 'Raft allows at most one leader per term. With two, both can accept writes and the logs split.' },
  'log-matching': { title: 'Two logs disagree', body: 'If two logs hold an entry with the same index and term, everything before it must match too. Here it does not.' },
  'leader-completeness': { title: 'A committed entry vanished', body: 'Every new leader must already hold all committed entries. This one is missing some, and will overwrite them elsewhere.' },
  'state-machine-safety': { title: 'Nodes applied different commands', body: 'Two nodes applied different commands at the same log position. From here on, their data has diverged for good.' },
  linearizability: { title: 'A client saw the impossible', body: 'No single order of these operations explains every answer the clients received. The store is lying to somebody.' },
  liveness: { title: 'The cluster got stuck', body: 'All faults healed, and yet no leader emerged or the replicas never agreed again.' },
  'node-panic': { title: 'A node crashed on its own', body: 'The code of a node gave up: it reached a state it considers impossible.' },
};
export const ruleTitle = (rule: string) => RULES[rule]?.title ?? `Rule broken: ${rule}`;

export interface Telling { tone: 'ok' | 'bad'; title: string; body: string }

export function tell(r: Report): Telling {
  const { bugs, faults } = r.scenario;
  if (!r.violation) {
    const under = faults.length ? `under ${faults.length} fault${faults.length === 1 ? '' : 's'}` : 'with no faults';
    if (r.stats.lin_unknown) {
      return { tone: 'ok', title: 'No verdict on this run', body: 'The cluster’s own rules held, but the client history was too tangled to check within budget, so linearizability was not checked to the end.' };
    }
    return {
      tone: 'ok', title: 'Nothing broke in this run',
      body: bugs.length
        ? `The bug is in there, but this run ${under} did not bring it out. Most seeds do not.`
        : `Every rule held ${under}. That is evidence, not proof: other runs could still differ.`,
    };
  }
  const rule = RULES[r.violation.rule];
  const body = rule?.body ?? '';
  return {
    tone: 'bad', title: ruleTitle(r.violation.rule),
    body: bugs.length ? body : `${body} No bug was switched on, so this is a bug in splitbrain itself. Please report the link.`,
  };
}

export function opText(o: Pick<HistoryOp, 'op' | 'key' | 'arg' | 'expect' | 'done' | 'ret'>): string {
  const q = (s: string | null) => (s === null ? 'nothing' : `“${s}”`);
  const what = {
    get: `get ${o.key}`, put: `put ${q(o.arg)} in ${o.key}`, append: `append ${q(o.arg)} to ${o.key}`,
    cas: `cas ${o.key} ${q(o.expect)} ⇒ ${q(o.arg)}`, delete: `delete ${o.key}`,
  }[o.op] ?? `${o.op} ${o.key}`;
  const ret = o.done === null || o.ret === null ? 'no reply'
    : o.ret === 'done' ? 'done' : 'value' in o.ret ? q(o.ret.value) : o.ret.swapped ? 'swapped' : 'refused';
  return `${what} → ${ret}`;
}
