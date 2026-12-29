# splitbrain

**Plant a famous bug in a Raft database. Watch thousands of simulated clusters hunt for the one unlucky run that exposes it. Get the failure back as a story of a dozen lines.**

![A hunt, the shrinking, and the replay of the failure it found](docs/media/hunt.webp)

Consensus bugs hide for years, because they need a crash, a slow message and an election to line up
within milliseconds. splitbrain makes that boring. It is a replicated key-value store written from
scratch in Rust, and a simulator that runs the *entire* cluster (network, disks, clocks, power
failures, clients) from a single seed. The same seed gives the same history, down to the last bit,
on your laptop and in a browser tab. So a failure found once can be replayed, shrunk and shared as a link.

The simulated code is not a model. The same replica runs as a [real server](crates/server) with
sockets and fsync, and gets killed with `kill -9` for a living.

```
$ splitbrain hunt --bug forget-vote
@@HUNT@@
```

## What it does

- **Hunts.** Runs about @@RUNS4@@ whole-cluster scenarios per second on 4 cores (@@EVENTS4@@ million events), each with its own
  mix of crashes, partitions, one-way links, torn writes, pauses, skewed clocks and membership changes.
- **Judges.** Checks Raft's safety properties after every step, and at the end asks a
  [linearizability checker](crates/check) whether any order of operations explains what the clients saw.
- **Shrinks.** Removes faults, nodes, clients and time for as long as the same rule still breaks.
- **Explains.** Prints the counterexample as a timeline, or replays it on a space-time diagram you can scrub, edit and break further.

![A minimal counterexample: a node forgets its vote and elects two leaders in one term](docs/media/hero.png)

## The bug zoo

Fourteen mistakes real implementations make, each one `if` away from correct code. Sizes are faults / nodes / client operations.

@@ZOO@@

*Medians over 11 hunts per bug, shrink sizes over 5: `splitbrain zoo`. Bugs that random faults rarely reach
get a [profile](crates/sim/src/generate.rs) with suitable cluster sizes and fault rates, never a script or a chosen victim.*

`commit-prior-term` is Figure 8 of the Raft paper: starting from random seeds, the hunt rediscovers it. `early-reconfig` is the
[membership change bug](https://groups.google.com/g/raft-dev/c/t4xj6dJTP6E) reported in the published algorithm in 2015.

## Why believe it

A test that is green proves little until you know what would turn it red.

| Question | Evidence | Reproduce |
|---|---|---|
| Is the correct version correct? | @@SOAK@@ | `splitbrain soak --seeds 2000000` |
| Does it catch bugs nobody designed it for? | An independent pass planted 37 subtle mistakes in the engine. The simulator noticed **27** at first contact. The survivors showed what was missing; it now notices 33. The first number is the fairer estimate. | `scripts/mutants.py` |
| Are the finds real? | For every bug, 200 failing seeds were rerun with only the bug removed. All passed. | see [DESIGN](docs/DESIGN.md) |
| Can the checker be trusted? | It agrees with a brute-force search on 150,000 random histories in the test suite. | `cargo test --release -p sb-check` |
| Is the browser running the same thing? | 400 full reports are byte-identical between x86-64 and WebAssembly. | `scripts/wasm-parity.mjs` |
| Does it survive reality? | Real processes: 141 `kill -9`s, 167 cut connections and 4 membership changes under 226,000 client operations. The recorded histories are linearizable, and two planted bugs are caught as a control. | `SB_CHAOS_SECONDS=60 cargo test --release -p sb-server --test chaos` |

**What it cannot tell you.** Random search is not proof. It does not simulate I/O errors, full disks, decay of old data or
malicious nodes, and a cluster that is merely slow passes. `kill -9` leaves the page cache intact, so only the
simulator tests power loss. The server has no authentication and is meant for study, not for your data.

## Try it

```sh
cargo build --release
target/release/splitbrain hunt --bug commit-prior-term   # find, shrink, explain
target/release/splitbrain soak --seeds 100000            # try to break the correct one
target/release/splitbrain help bugs
```

The playground (needs Node 22):

```sh
rustup target add wasm32-unknown-unknown
scripts/build-wasm.sh && cd web && npm ci && npm run dev
```

A real cluster on real sockets: see [crates/server](crates/server).

## How it is built

```
raft      consensus without I/O ─┐
kv        state machine, sessions ├─ replica ─┬─ sim ── explore ─┬─ CLI
storage   log, crash recovery   ─┘            │                  └─ wasm ── web
                                              └─ server: TCP, files
check     linearizability, used by sim and server
```

Three decisions carry the rest:

1. **No I/O in the core.** Raft is a function from inputs to outputs. Whoever calls it owns time, disks and sockets,
   so the simulator can own all three. The engine, storage and checker use no third-party crates.
2. **Randomness by identity, not by stream.** What happens to the ninth message from n1 to n2 is a hash of the seed and
   *that message*, not the next draw of a shared generator. Removing one fault therefore leaves the rest of the run alone, which is what makes shrinking work.
3. **Bugs live in the real code**, at the line where people get them wrong, instead of in a copy made for the demo.

[docs/DESIGN.md](docs/DESIGN.md) has the details. The engine implements pre-vote, check-quorum, ReadIndex reads, snapshots, single-server membership
changes, batching with pipelining and exactly-once client sessions.

Related work that inspired this: FoundationDB's simulation, TigerBeetle's VOPR, Jepsen and Porcupine, and Diego Ongaro's RaftScope.

## License

MIT
