# splitbrain: design and contracts

A Raft-replicated key-value store whose whole cluster (network, disks, clocks, clients) can run
inside a deterministic simulator, natively or in a browser tab. Give it a seed and it produces one
exact history. Switch on a classic consensus bug, and it hunts for a seed that exposes it, shrinks
the failure to a minimal scenario, and lets you scrub through it. The same replica code runs on
real sockets and disks.

```
 raft (sans-I/O) ─┐
 kv (state mach.) ├─ replica ─┬─ sim ── explore ── CLI
 storage (WAL)   ─┘           │    └────── wasm ── web
                              └─ server (TCP + files, kill -9 tested)
                 check (linearizability) used by sim, explore and server
```

## Ground rules

- **Determinism.** `raft kv storage replica check sim` never touch wall clocks, threads, ambient
  randomness, floats in decisions, or `HashMap`/`HashSet` iteration order (use BTree collections).
  A scenario yields a byte-identical trace on x86-64 and wasm32.
- **Tests first.** Write the test, see it fail, then implement. Commit tests in their own commit
  (`test(raft): ...`) before the implementation (`feat(raft): ...`).
- **Correct mode is sacred.** With `BugSet::NONE` nothing may ever be violated. A violation there is
  a real bug in our code: fix it, add its seed as a regression test. Never loosen a check for it.
- Bugs live behind `if bugs.has(Bug::X)` at the exact line a real implementation gets wrong, with a
  short comment on the correct behaviour. They must be faithful, not caricatures.
- `raft kv storage replica check` have zero third-party dependencies; `sim explore wasm` only serde/serde_json.
- Never claim a number that was not measured by a command in the repo.

## Crate contracts

`crates/raft/src/{types,bugs}.rs`, `crates/kv/src/types.rs` and `crates/storage/src/disk.rs` are contracts.

### raft
```rust
pub struct Config { pub id: NodeId, pub initial_voters: Membership, pub election_ticks: u32 /*10; timeout is uniform in [n,2n)*/,
  pub heartbeat_ticks: u32 /*2*/, pub max_batch: usize /*64 entries*/, pub seed: u64, pub bugs: BugSet }
impl Raft {
  pub fn new(cfg: Config, restored: Restored) -> Raft;
  pub fn tick(&mut self);
  pub fn step(&mut self, from: NodeId, msg: Message);
  pub fn propose(&mut self, data: Vec<u8>) -> Result<Index, ProposeError>;
  pub fn propose_config(&mut self, m: Membership) -> Result<Index, ProposeError>;
  pub fn read_index(&mut self, ctx: u64) -> Result<(), ProposeError>; // answer arrives in Ready.reads / reads_aborted
  pub fn compact(&mut self, snapshot: Snapshot);  // host applied up to snapshot.meta.last_index; drop that prefix
  pub fn membership_at(&self, index: Index) -> Membership; // for building snapshots
  pub fn has_ready(&self) -> bool;
  pub fn ready(&mut self) -> Ready;               // drains
  // accessors: id() role() term() vote() commit_index() last_index() last_term() leader_hint() membership()
  //            term_at(i)->Option<Term> entries_from(i)->&[Entry] first_index() next_index(peer) match_index(peer)
}
```
Features: pre-vote with leader stickiness, no-op on election, conflict back-tracking hints, batched
replication with pipelining, snapshot transfer, ReadIndex, single-server membership changes, a removed
leader steps down after commit. A learner-less joining node boots with an empty membership and stays
passive until it hears from a leader. `propose_config` requires an entry committed in the current term.
`commit_index` starts at the snapshot index after boot.

### storage
`codec`: `encode_message/decode_message`, `encode_entry/...`, `encode_command/...`, `encode_snapshot/...`:
compact little-endian, length-prefixed; decoders return `Result<_, CodecError>` and never panic or over-allocate on hostile input. `crc32` by hand.
```rust
impl Wal {
  pub fn open<D: Disk>(disk: &mut D, bugs: BugSet) -> io::Result<(Wal, Restored)>;
  pub fn append<D: Disk>(&mut self, disk: &mut D, hard: Option<HardState>, entries: &[Entry]) -> io::Result<()>; // overlapping index truncates logically
  pub fn install_snapshot<D: Disk>(&mut self, disk: &mut D, snap: &Snapshot, hard: HardState, tail: &[Entry]) -> io::Result<()>;
  pub fn on_synced<D: Disk>(&mut self, disk: &mut D) -> io::Result<()>; // older segments may now go
}
```
Segments `wal-<16 hex>`; records `[len u32][crc32 u32][kind u8 + body]`. A snapshot starts a new segment
holding snapshot + hard state + tail, and older segments are deleted only after that segment is durable.
Recovery uses the newest segment whose header is intact, stops at the first bad record, truncates the torn tail.
Also ships `MemDisk` (plain, always durable) for tests.

### kv
`KvStore::{new, apply(&Command)->Reply, read(&Op)->Reply, snapshot()->Vec<u8>, restore(&[u8])->Result, get(), len(), digest()->u64}` with session
table `client -> (last seq, last reply)`; a stale or repeated seq returns the cached reply without re-applying.
Constructor takes `BugSet` flags as plain bools (`dedup`, `snapshot_sessions`) so kv stays dependency-free.

### replica
```rust
pub enum Input { Tick, Peer { from: NodeId, msg: Message }, Client { req: u64, cmd: Command }, Reconfig { req: u64, voters: Membership } }
pub enum ClientResult { Ok(Reply), NotLeader { hint: Option<NodeId> }, Busy }
pub struct Output { pub needs_sync: bool, pub messages: Vec<(NodeId, Message)>, pub replies: Vec<(u64, ClientResult)> }
pub struct ReplicaConfig { raft: raft::Config, snapshot_every: u64 /* applied entries between snapshots, 0 = never */ }
impl Replica<D: Disk> {
  pub fn open(cfg, disk: D) -> io::Result<Self>;
  pub fn handle(&mut self, input: Input) -> io::Result<Output>; // writes to disk (unsynced)
  pub fn synced(&mut self) -> io::Result<()>;                   // host calls after disk.sync()
  pub fn raft(&self) -> &Raft; pub fn kv(&self) -> &KvStore; pub fn applied(&self) -> Index; pub fn disk(&self)/disk_mut/into_disk
}
```
The host must, when `needs_sync`, call `disk.sync()` then `synced()` before releasing `messages`/`replies`.
Gets use ReadIndex; writes go through the log. A reply for a request whose entry was overwritten is never `Ok`.

### check
```rust
pub trait Model { type State: Clone+Eq+Ord(or Hash); type Op; type Ret; fn init(); fn step(&State,&Op,Option<&Ret>) -> Option<State>; } // None ret = unknown outcome
pub struct Operation<O,R> { pub id: u64, pub client: u64, pub op: O, pub ret: Option<R>, pub call: u64, pub done: Option<u64> /*None = never returned: may take effect any time later, or never*/ }
pub enum Verdict { Linearizable { order: Vec<u64> }, Violation { culprits: Vec<u64> /*op ids: a small sub-history that is still non-linearizable*/, explanation: String }, Unknown { explored: u64 } }
pub fn check_kv(history: &[Operation<Op, Reply>], budget: u64) -> Verdict; // Wing-Gong/Lowe with memoised state, partitioned per key
```

### sim
A **Scenario** is plain data and fully determines a run.
```rust
pub struct Scenario { pub seed: u64, pub nodes: u8 /*1..=7*/, pub clients: u8, pub ops_per_client: u16, pub keys: u8,
  pub horizon_ms: u32, pub net: Net, pub disk: DiskCfg, pub snapshot_every: u64, pub bugs: Vec<String>, pub faults: Vec<Fault> }
pub struct Net { pub min_us: u32, pub max_us: u32, pub drop_ppm: u32, pub dup_ppm: u32 }
pub struct DiskCfg { pub min_us: u32, pub max_us: u32 }           // fsync latency
pub struct Fault { pub at_us: u64, pub dur_us: u64, pub kind: FaultKind }  // self-healing interval
pub enum FaultKind { Crash{node}, Partition{group: Vec<u8>} /*group vs rest*/, CutLink{from,to} /*one-way*/, Pause{node},
  ClockRate{node, permille /*1000 = normal*/}, Slow{node, extra_us} /*latency on its links*/, AddNode{node}, RemoveNode{node} }
```
serde JSON; `#[serde(tag = "kind", rename_all = "kebab-case")]` flattened into `Fault`:
`{"at_us":120000,"dur_us":300000,"kind":"crash","node":2}`. Node ids are 1-based. `Scenario::generate(seed, profile/bugs)` makes a random one (swarm-style:
each seed randomly enables a subset of fault kinds and tunes their rates).

- **Stable randomness.** Every random decision is a hash of `(seed, purpose, stable identity)`, e.g. a message's
  fate hashes `(from, to, n-th message on that link)`, never a draw from one shared stream. So removing one
  fault does not reshuffle the rest of the run; shrinking depends on this.
- Virtual time in µs, one event queue ordered by `(time, insertion seq)`. Tick = 10 ms of *local* clock.
- `SimDisk` implements `Disk`; `sync` completes after a simulated latency, during which the node processes nothing and its
  output is withheld. A crash in that window (or with a no-fsync bug, at any time) keeps a hashed prefix of each file's unsynced bytes, optionally with
  a corrupted last chunk (torn write).
- Clients retry on timeout with the same `(client, seq)`, follow leader hints, and record invoke/return times. An op unanswered at the end has `done = None`.
- After the horizon all faults heal and there is a quiet period, after which a liveness check requires a leader and converged replicas (correct mode only reports it as rule `liveness`).
- Invariants checked on every step: `election-safety` (≤1 leader per term), `log-matching`, `leader-completeness`,
  `state-machine-safety` (same command applied at each index everywhere, also across restarts), and at the end `linearizability`.
  A panic/recovery error inside a node is reported as rule `node-panic` where the platform allows, never hidden.

```rust
pub fn run(s: &Scenario, opts: &RunOpts{ trace: bool, stop_on_violation: bool }) -> Report;
pub struct Report { pub violation: Option<Violation>, pub hash: u64 /*of the full event stream*/, pub stats: Stats, pub history: Vec<HistoryOp>, pub trace: Vec<TraceEvent> }
```

#### Report JSON (contract between sim, wasm and web)
```jsonc
{ "scenario": {…}, "hash": "16 hex digits",
  "violation": null | {"rule":"linearizability","t":812345,"detail":"human sentence","nodes":[1,3],"ops":[17,21]},
  "stats": {"events":0,"messages":0,"dropped":0,"elections":0,"crashes":0,"fsyncs":0,"ops_ok":0,"ops_total":0,"end_us":0},
  "history": [{"id":1,"client":1,"op":"append","key":"k0","arg":"c1.3;","expect":null,"call":1200,"done":5400|null,"ret":"done"|{"value":"…"|null}|{"swapped":true}|null}],
  "trace": [ // ordered by t (µs)
    {"t":0,"k":"node","n":1,"up":true,"role":"follower|pre-candidate|candidate|leader","term":0,"vote":null,"commit":0,"applied":0,"snap":0,"voters":[1,2,3],
      "log":{"from":1,"entries":[[term,"noop|config|short label"],…]}}, // emitted whenever anything in it changed. "log" optional: replaces the log from index `from` on. Log starts at snap+1
    {"t":0,"k":"send","id":7,"from":1,"to":2,"type":"vote|vote-reply|append|append-reply|snapshot","term":1,"info":"short human text","arrive":t|null}, // null = will be lost
    {"t":0,"k":"recv","id":7}, {"t":0,"k":"drop","id":7,"why":"loss|partition|down|paused"}, // dup deliveries give a second recv
    {"t":0,"k":"fault","i":0,"on":true}, // index into scenario.faults; on=false when it heals
    {"t":0,"k":"invoke","op":1,"client":1,"to":2}, {"t":0,"k":"return","op":1},
    {"t":0,"k":"violation","rule":"…"} ] }
```

### explore
`hunt(bugs, seed range, threads, budget) -> first failing scenario + stats`, `shrink(&Scenario, rule, progress cb) -> Scenario` (delta debugging over faults, then
fault durations/times, nodes, clients, ops, keys, horizon, network noise; keeps the same violation rule), and a step-wise `Shrinker`
(`next() -> progress`) usable from a single-threaded browser worker.
CLI binary `splitbrain`: `run`, `hunt --bug X`, `shrink file`, `replay <file|link>`, `soak --seeds N` (correct mode), `zoo` (table: seeds and simulated time to find each bug, shrink ratio), `bench`.
Permalink: base64url of compact scenario JSON.

### wasm
Raw C ABI: `sb_alloc(len)->ptr`, `sb_free(ptr,len)`, and calls taking `(ptr,len)` UTF-8 JSON and returning a pointer to `[u32 len][JSON bytes]`:
`sb_generate {"seed":"123","bugs":[…]}` → scenario · `sb_run scenario` → report · `sb_hunt {"bugs":[…],"from":"0","count":200}` → `{"tried":n,"found":scenario|null,"rule":…}` ·
`sb_shrink_start {"scenario":…}` / `sb_shrink_step {"budget":n}` → `{"done":bool,"scenario":…,"runs":n,"size":…}` · `sb_bugs` → `[{"name","describe"}]` ·
`sb_account scenario` → `{"setting":"3 nodes, …","beats":[{"t":µs,"text":"n2 becomes leader of term 1","kind":"leader","weight":"note|turn|broken","nodes":[2],"op":id|null}]}`: the run retold up to its first violation; kinds are `sb_explore::Kind` in kebab case.
Errors: `{"error":"…"}`. u64 seeds are decimal strings in JSON everywhere (JS numbers lose precision).

### server
`sb-server --id 1 --listen A --peers 1=..,2=..,3=.. --data DIR` and `sb-client`. `std::net` + threads, length-prefixed frames of the storage codec, `FileDisk` with real fsync.
Chaos test: spawns 3-5 real processes, `kill -9`s and restarts them (and cuts links through an in-test TCP proxy) under concurrent client load, then feeds the recorded real history to `check`.
