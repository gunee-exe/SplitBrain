//! Behaviour of a running server that needs no chaos to show.
use crate::cluster::Cluster;
use crate::one_at_a_time;
use sb_kv::{Op, Reply};
use sb_raft::Role;
use sb_server::client::{Client, Error, Timeouts};
use sb_server::protocol::{receive, send, Call, Greeting, Hello, Request, Response};
use std::fs;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::process::{Command, Output, Stdio};
use std::time::Duration;

fn get(client: &mut Client, key: &str) -> Reply {
    client.execute(Op::Get { key: key.into() }).unwrap()
}

fn append(client: &mut Client, key: &str, value: &str) -> Result<Reply, Error> {
    client.execute(Op::Append {
        key: key.into(),
        value: value.into(),
    })
}

fn sb_client(cluster: &Cluster, words: &[&str]) -> Output {
    let peers: Vec<String> = cluster
        .addresses()
        .iter()
        .map(|(id, address)| format!("{id}={address}"))
        .collect();
    Command::new(env!("CARGO_BIN_EXE_sb-client"))
        .args(["--peers", &peers.join(",")])
        .args(words)
        .output()
        .unwrap()
}

#[test]
fn the_command_line_client() {
    let _alone = one_at_a_time();
    let cluster = Cluster::start(3, None);
    let run = |words: &[&str]| {
        let output = sb_client(&cluster, words);
        let text = String::from_utf8(output.stdout).unwrap();
        (output.status.code().unwrap(), text)
    };
    let quiet = |code| (code, String::new());
    assert_eq!(run(&["get", "k"]), quiet(1));
    assert_eq!(run(&["put", "k", "one"]), quiet(0));
    assert_eq!(run(&["append", "k", "two"]), quiet(0));
    assert_eq!(run(&["get", "k"]), (0, "onetwo\n".to_owned()));
    assert_eq!(run(&["cas", "k", "wrong", "x"]), quiet(1));
    assert_eq!(run(&["cas", "k", "onetwo", "x"]), quiet(0));
    assert_eq!(run(&["cas", "--absent", "k", "y"]), quiet(1));
    assert_eq!(run(&["delete", "k"]), quiet(0));
    assert_eq!(run(&["cas", "--absent", "k", "y"]), quiet(0));
    assert_eq!(run(&["get", "k"]), (0, "y\n".to_owned()));
    assert_eq!(run(&["frobnicate", "k"]), quiet(2));
    // Nobody can reach it, so it would only weaken the cluster.
    assert_eq!(run(&["add", "9"]), quiet(3));

    let (code, text) = run(&["status"]);
    assert_eq!(code, 0);
    assert_eq!(text.matches("members=[1, 2, 3]").count(), 3, "{text}");
    assert_eq!(text.matches("Leader").count(), 1, "{text}");

    let (code, text) = run(&["bench", "--seconds", "1", "--clients", "4"]);
    assert_eq!(code, 0);
    for word in ["writes", "reads", "p50", "p99.9"] {
        assert!(text.contains(word), "{text}");
    }
}

#[test]
fn everything_survives_killing_everyone() {
    let _alone = one_at_a_time();
    let mut cluster = Cluster::start(3, None);
    let mut client = cluster.client();
    // Beyond the snapshot threshold, so that both snapshot and log are needed.
    for n in 0..350 {
        append(&mut client, &format!("k{}", n % 7), "x").unwrap();
    }
    for id in cluster.running() {
        cluster.kill(id);
    }
    for id in 1..=3 {
        cluster.launch(id);
    }
    for n in 0..7 {
        let expected = Reply::Value(Some("x".repeat(50)));
        assert_eq!(get(&mut client, &format!("k{n}")), expected);
    }
    assert!(cluster.leader().unwrap().snapshot >= 300);
}

#[test]
fn a_single_server_is_a_cluster_whose_last_member_stays() {
    let _alone = one_at_a_time();
    let cluster = Cluster::start(1, None);
    let mut client = cluster.client();
    append(&mut client, "k", "v").unwrap();
    // It is a member already, so this is done.
    client.add_member(1).unwrap();
    assert!(matches!(client.remove_member(1), Err(Error::Refused(_))));
    let status = client.status(1).unwrap();
    assert_eq!((status.role, status.members), (Role::Leader, vec![1]));
}

#[test]
fn strangers_and_noise_cost_only_their_own_connection() {
    let _alone = one_at_a_time();
    let cluster = Cluster::start(1, None);
    let mut client = cluster.client();
    append(&mut client, "k", "v").unwrap();
    let address = &cluster.addresses()[&1];

    let mut hello = Vec::new();
    send(&mut hello, &Hello::Client, 100).unwrap();
    let with_hello = |rest: &[u8]| [&hello, rest].concat();
    for noise in [
        b"GET / HTTP/1.1\r\n\r\n".to_vec(),
        vec![0xff; 100_000],
        with_hello(&u32::MAX.to_le_bytes()),
        with_hello(&[3, 0, 0, 0, 1, 2, 3]),
    ] {
        let mut stream = TcpStream::connect(address).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        // It may hang up on us before we are done.
        let _ = stream.write_all(&noise);
        let mut answer = Vec::new();
        let ended = stream.read_to_end(&mut answer);
        let timed_out = ended.is_err_and(|e| e.kind() == std::io::ErrorKind::WouldBlock);
        assert!(!timed_out, "still connected after {:?}", &noise[..4]);
    }

    let mut stream = TcpStream::connect(address).unwrap();
    let lost = Hello::Peer {
        from: 2,
        to: 3,
        advertise: "127.0.0.1:1".into(),
    };
    send(&mut stream, &lost, 100).unwrap();
    let greeting = receive(&mut stream, 1000).unwrap();
    assert!(matches!(greeting, Some(Greeting::Refused(_))));

    assert_eq!(get(&mut client, "k"), Reply::Value(Some("v".into())));
}

/// Its answers fill all buffers there are. Everybody else must not notice.
#[test]
fn a_client_that_never_listens_is_dropped() {
    let _alone = one_at_a_time();
    let cluster = Cluster::start(1, None);
    let mut client = cluster.client();
    let value = "x".repeat(500_000);
    append(&mut client, "big", &value).unwrap();

    let mut deaf = TcpStream::connect(&cluster.addresses()[&1]).unwrap();
    send(&mut deaf, &Hello::Client, 100).unwrap();
    let greeting: Option<Greeting> = receive(&mut deaf, 1000).unwrap();
    assert_eq!(greeting, Some(Greeting::Welcome { id: 1 }));
    let request = Request {
        req: 1,
        call: Call::Execute(sb_kv::Command {
            client: 1,
            seq: 1,
            op: Op::Get { key: "big".into() },
        }),
    };
    deaf.set_write_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    for _ in 0..3000 {
        if send(&mut deaf, &request, 1000).is_err() {
            break;
        }
    }
    append(&mut client, "k", "v").unwrap();
    assert_eq!(get(&mut client, "k"), Reply::Value(Some("v".into())));

    let mut received = 0;
    deaf.set_read_timeout(Some(Duration::from_secs(10)))
        .unwrap();
    while let Ok(Some(Response { .. })) = receive(&mut deaf, 1 << 20) {
        received += 1;
    }
    assert!(received < 3000, "all answers were kept for it");
}

/// Connects as a client. `None` if we are not welcome.
fn connect(address: SocketAddr) -> Option<TcpStream> {
    let mut stream = TcpStream::connect(address).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    send(&mut stream, &Hello::Client, 100).unwrap();
    let greeting = receive(&mut stream, 1000).ok().flatten();
    matches!(greeting, Some(Greeting::Welcome { .. })).then_some(stream)
}

/// A leader without followers keeps the requests it cannot answer for as long as that lasts. It
/// must not keep the connections, or clients trying again would in the end use them all up.
#[test]
#[cfg(target_os = "linux")]
fn a_request_without_an_answer_does_not_hold_on_to_its_connection() {
    let _alone = one_at_a_time();
    let mut cluster = Cluster::start(3, None);
    let leader = cluster.wait_for_leader().id;
    append(&mut cluster.client(), "k", "v").unwrap();
    let address = cluster.backend(leader);
    let mut clients: Vec<TcpStream> = (0..20).map(|_| connect(address).unwrap()).collect();
    for id in (1..=3).filter(|id| *id != leader) {
        cluster.kill(id);
    }
    for (client, stream) in (1..).zip(&mut clients) {
        let op = Op::Delete { key: "k".into() };
        let request = Request {
            req: 1,
            call: Call::Execute(sb_kv::Command { client, seq: 1, op }),
        };
        send(stream, &request, 1000).unwrap();
    }
    std::thread::sleep(Duration::from_millis(200));
    drop(clients);

    let writers = || {
        let tasks = fs::read_dir(format!("/proc/{}/task", cluster.pid(leader))).unwrap();
        let names =
            tasks.filter_map(|task| fs::read_to_string(task.ok()?.path().join("comm")).ok());
        names.filter(|name| name.trim() == "responses").count()
    };
    let deadline = std::time::Instant::now() + Duration::from_secs(3);
    while writers() > 0 {
        assert!(std::time::Instant::now() < deadline, "{} left", writers());
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// Without a file to start the next log segment in, a server cannot go on. 1024 is what most
/// systems allow a process to have open; this one gets less, so that the test stays within that.
#[test]
fn a_crowd_of_clients_leaves_enough_files_for_the_log() {
    let _alone = one_at_a_time();
    let cluster = Cluster::start_limited(1, None, "ulimit -n 600");
    let mut client = cluster.client();
    append(&mut client, "k", "v").unwrap();
    let address = cluster.backend(1);
    let crowd: Vec<TcpStream> = (0..650).map_while(|_| connect(address)).collect();
    assert!(crowd.len() < 650, "no limit was reached");
    // More than one segment's worth.
    for _ in 0..400 {
        append(&mut client, "k", "v").unwrap();
    }
    drop(crowd);
    assert!(cluster.wait_for_leader().snapshot >= 300);
}

#[test]
fn a_data_directory_cannot_be_shared() {
    let _alone = one_at_a_time();
    let cluster = Cluster::start(1, None);
    cluster.wait_for_leader();
    let output = Command::new(env!("CARGO_BIN_EXE_sb-server"))
        .args(["--id", "1", "--peers", "1=127.0.0.1:1"])
        .args(["--listen", "127.0.0.1:0", "--data"])
        .arg(cluster.data_dir(1))
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1));
    let text = String::from_utf8(output.stderr).unwrap();
    assert!(text.contains("in use"), "{text}");
}

/// Deleting a log that will not open looks like a way out, and is a way to lose data.
#[test]
fn a_server_whose_log_was_deleted_does_not_start() {
    let _alone = one_at_a_time();
    let mut cluster = Cluster::start(1, None);
    cluster.wait_for_leader();
    cluster.kill(1);
    for entry in fs::read_dir(cluster.data_dir(1)).unwrap() {
        let path = entry.unwrap().path();
        if path
            .file_name()
            .unwrap()
            .to_string_lossy()
            .starts_with("wal-")
        {
            fs::remove_file(path).unwrap();
        }
    }
    let mut server = Command::new(env!("CARGO_BIN_EXE_sb-server"))
        .args(["--id", "1", "--peers", "1=127.0.0.1:1"])
        .args(["--listen", "127.0.0.1:0", "--data"])
        .arg(cluster.data_dir(1))
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    // It says so before it listens. If it does listen, it would do so forever.
    let mut stdout = server.stdout.take().unwrap();
    let started = stdout.read(&mut [0]).unwrap() > 0;
    let _ = server.kill();
    let output = server.wait_with_output().unwrap();
    assert!(!started, "it started with an empty log");
    let text = String::from_utf8(output.stderr).unwrap();
    assert!(text.contains("new number"), "{text}");
}

/// The file size limit stands in for a full disk: the write stops halfway through a record.
#[test]
fn a_failing_disk_stops_the_server_and_loses_nothing_acknowledged() {
    let _alone = one_at_a_time();
    let mut cluster = Cluster::start(1, None);
    cluster.wait_for_leader();
    cluster.kill(1);

    // Signal 25, SIGXFSZ, would kill the process before it sees the error.
    let script = r#"trap "" 25; ulimit -f 100; exec "$0" "$@""#;
    let mut server = Command::new("sh")
        .args(["-c", script, env!("CARGO_BIN_EXE_sb-server")])
        .args(["--id", "1", "--peers", "1=127.0.0.1:1"])
        .args(["--listen", "127.0.0.1:0", "--data"])
        .arg(cluster.data_dir(1))
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut line = [0; "listening on 127.0.0.1:".len() + 5];
    let mut stdout = server.stdout.take().unwrap();
    let n = stdout.read(&mut line).unwrap();
    let address = std::str::from_utf8(&line[..n]).unwrap().trim();
    let address = address.strip_prefix("listening on ").unwrap().to_owned();

    let timeouts = Timeouts {
        attempt: Duration::from_millis(500),
        total: Duration::from_secs(2),
    };
    let mut client = Client::new([(1, address)].into(), timeouts);
    let mut acknowledged = 0;
    while append(&mut client, "k", &"x".repeat(1000)).is_ok() {
        acknowledged += 1;
        if acknowledged > 1000 {
            let _ = server.kill();
            panic!("the limit had no effect");
        }
    }
    let output = server.wait_with_output().unwrap();
    assert_eq!(output.status.code(), Some(1), "it must exit by itself");
    assert!(acknowledged > 10);

    cluster.launch(1);
    let Reply::Value(Some(value)) = get(&mut cluster.client(), "k") else {
        panic!("everything is gone");
    };
    // The one that failed was cut short on disk, so it cannot have made it.
    assert_eq!(value.len(), acknowledged * 1000);
    assert!(fs::read_dir(cluster.data_dir(1)).unwrap().count() >= 3);
}

/// The first thing a joining server needs is an address book, the second is to be let in.
#[test]
fn a_server_joins_and_catches_up_from_a_snapshot() {
    let _alone = one_at_a_time();
    let mut cluster = Cluster::start(1, None);
    let mut client = cluster.client();
    for _ in 0..400 {
        append(&mut client, "k", "x").unwrap();
    }
    cluster.launch(2);
    while let Err(e) = client.add_member(2) {
        // Until it has introduced itself.
        assert!(matches!(e, Error::Refused(_)), "{e}");
        std::thread::sleep(Duration::from_millis(20));
    }
    cluster.wait_for_convergence();
    let newcomer = cluster.client().status(2).unwrap();
    assert_eq!(newcomer.members, [1, 2]);
    assert!(newcomer.snapshot >= 300, "{newcomer:?}");
}
