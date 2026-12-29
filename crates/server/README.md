# sb-server

The simulated replica as a real key-value store: TCP, files, fsync, nothing but `std`.

```sh
cargo build --release -p sb-server
P=1=127.0.0.1:7001,2=127.0.0.1:7002,3=127.0.0.1:7003
for i in 1 2 3; do target/release/sb-server --id $i --listen 127.0.0.1:700$i --peers $P --data /tmp/sb/$i & done

target/release/sb-client --peers $P put greeting hello
target/release/sb-client --peers $P get greeting
target/release/sb-client --peers $P status
target/release/sb-client --peers $P bench --clients 16 --seconds 5
```

**There is no authentication and no encryption.** Whoever reaches the port owns the data. Servers
listen on localhost by default; between machines, use a private network or a tunnel.

## Growing, shrinking, replacing

```sh
target/release/sb-server --id 4 --listen 127.0.0.1:7004 --peers $P --data /tmp/sb/4 --join &
target/release/sb-client --peers $P add 4
target/release/sb-client --peers $P,4=127.0.0.1:7004 remove 1
```

- The new server contacts the others, which is how they learn its address. Until one of them has
  heard from it, `add` is refused.
- `--peers` decides who founds the cluster on the very first start only. After that the data
  directory knows, and the flag is just a list of addresses.
- **Never bring a server back under its old number with an empty disk**, neither as a founder nor
  with `--join`. It has forgotten its votes and the entries it acknowledged. Say 1 and 2 of three
  servers confirm a write while 3 is away; if 2 then starts from nothing, 2 and 3 are a majority
  that has never heard of that write, and it is lost. Remove the server, and add a new one with a
  number that was never used.
- A server refuses to start if its data directory has lost the log but not the `identity` file. If
  the whole directory is gone it cannot tell, and neither can the others: they do not keep track
  of whose disk is whose.

## Stopping

Kill it, in any way. There is no shutdown procedure, and recovery is the ordinary way to start.
The server also stops by itself when a write or an fsync fails, since after that nobody knows what
is on the disk.

## Testing

`cargo test -p sb-server` takes about a minute. `tests/chaos` runs clusters of three and five
processes, kills them with SIGKILL, cuts and delays connections and changes the membership, while
clients record what they were told. The checker then has to find an order that explains it all. As
a control, the same test with a server that applies retries twice (`--bug no-dedup`), and one that
answers reads without checking that it still leads (`--bug stale-read`), has to end in a violation.

```sh
SB_CHAOS_SECONDS=300 SB_CHAOS_SEED=7 cargo test -p sb-server --test chaos -- --nocapture under_fire
```

What this does **not** show is that fsync is called in the right places. A killed process leaves
its writes in the page cache, where the next one finds them, so even a server that never syncs
passes. Power loss with lost and torn writes is what the simulator is for (`sb-storage` and
`sb-replica` test it as well).

## Known limits

- A snapshot is one message of at most 256 MiB. A server that has fallen behind the log of a
  larger store cannot catch up. Requests are limited to 1 MiB.
- Snapshots are taken on the thread that does everything else, so a large store pauses for them.
- Client sessions never expire. Every client id ever used, one per run of `sb-client`, costs some
  memory on every server.
- At most 512 connections, beyond which clients are turned away, and one open file for each. Start
  it with a limit of 1024 open files or more (`ulimit -n`): if a log segment cannot be opened, the
  server stops.
- A connection whose other end vanished without closing it is noticed only when TCP gives up on
  it or the other end returns.
