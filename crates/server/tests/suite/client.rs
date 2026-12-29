use sb_kv::{Op, Reply};
use sb_server::client::{Client, Error, Timeouts};
use sb_server::protocol::{receive, send, Answer, Greeting, Hello, Request, Response};
use std::net::TcpListener;
use std::sync::mpsc::{channel, Receiver};
use std::thread;
use std::time::{Duration, Instant};

/// Server 1 takes the command and dies, server 2 has an address that cannot be used. The command
/// may have taken effect, so nobody must be told that it was turned down.
#[test]
fn a_bad_address_does_not_hide_that_the_outcome_is_unknown() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap().to_string();
    let server = thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let hello: Option<Hello> = receive(&mut stream, 1000).unwrap();
        assert_eq!(hello, Some(Hello::Client));
        send(&mut stream, &Greeting::Welcome { id: 1 }, 1000).unwrap();
        let request: Option<Request> = receive(&mut stream, 1000).unwrap();
        assert!(request.is_some(), "it was not sent");
    });

    let timeouts = Timeouts {
        attempt: Duration::from_millis(200),
        total: Duration::from_millis(500),
    };
    let servers = [(1, address), (2, "no\0host:1".to_owned())];
    let result = Client::new(servers.into(), timeouts).execute(Op::Delete { key: "k".into() });
    server.join().unwrap();
    assert!(matches!(result, Err(Error::Unanswered(_))), "{result:?}");
}

#[test]
fn a_command_that_cannot_be_sent_is_refused() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap().to_string();
    thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let _: Option<Hello> = receive(&mut stream, 1000).unwrap();
        send(&mut stream, &Greeting::Welcome { id: 1 }, 1000).unwrap();
        let _: Option<Request> = receive(&mut stream, 1000).unwrap();
    });
    let result = Client::new([(1, address)].into(), Timeouts::default()).execute(Op::Put {
        key: "k".into(),
        value: "x".repeat(2 << 20),
    });
    assert!(matches!(result, Err(Error::Refused(_))), "{result:?}");
}

/// A server that gives every request the same answer, or none. Returns its address and, for each
/// connection that has ended, how long that lasted.
fn parrot(id: u64, answer: Option<Answer>) -> (String, Receiver<Duration>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap().to_string();
    let (lifetimes, ended) = channel();
    thread::spawn(move || {
        for stream in listener.incoming() {
            let mut stream = stream.unwrap();
            let began = Instant::now();
            let _ = receive::<Hello>(&mut stream, 1000);
            let _ = send(&mut stream, &Greeting::Welcome { id }, 1000);
            while let Ok(Some(Request { req, .. })) = receive(&mut stream, 1000) {
                if let Some(answer) = answer.clone() {
                    let _ = send(&mut stream, &Response { req, answer }, 1000);
                }
            }
            let _ = lifetimes.send(began.elapsed());
        }
    });
    (address, ended)
}

/// Whatever the reason, it is not what we asked for.
#[test]
fn an_answer_to_another_request_is_not_taken_for_ours() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap().to_string();
    thread::spawn(move || {
        for stream in listener.incoming() {
            let mut stream = stream.unwrap();
            let _ = receive::<Hello>(&mut stream, 1000);
            let _ = send(&mut stream, &Greeting::Welcome { id: 1 }, 1000);
            let req = 77;
            let answer = Answer::Done(Reply::Done);
            let _ = send(&mut stream, &Response { req, answer }, 1000);
            // Wait for the client to hang up.
            while let Ok(Some(_)) = receive::<Request>(&mut stream, 1000) {}
        }
    });
    let timeouts = Timeouts {
        attempt: Duration::from_millis(100),
        total: Duration::from_millis(300),
    };
    let mut client = Client::new([(1, address)].into(), timeouts);
    let result = client.execute(Op::Delete { key: "k".into() });
    assert!(matches!(result, Err(Error::Unanswered(_))), "{result:?}");
}

/// Server 1 has been removed and still believes in server 3, which knows nothing. Going where
/// they point and then to the next in line leads from one to the other forever.
#[test]
fn stale_hints_do_not_keep_a_client_from_the_leader() {
    let (stale, _) = parrot(1, Some(Answer::NotLeader { hint: Some(3) }));
    let (leader, _) = parrot(2, Some(Answer::Done(Reply::Done)));
    let (lost, _) = parrot(3, Some(Answer::NotLeader { hint: None }));
    let timeouts = Timeouts {
        attempt: Duration::from_secs(1),
        total: Duration::from_secs(2),
    };
    let servers = [(1, stale), (2, leader), (3, lost)];
    let mut client = Client::new(servers.into(), timeouts);
    let reply = client.execute(Op::Delete { key: "k".into() });
    assert_eq!(reply, Ok(Reply::Done));
}

/// Every retry of a write is one more entry in the log. A cluster that is merely slow must not
/// be given more work for it.
#[test]
fn patience_grows_with_every_timeout() {
    let (address, ended) = parrot(1, None);
    let timeouts = Timeouts {
        attempt: Duration::from_millis(100),
        total: Duration::from_millis(600),
    };
    let mut client = Client::new([(1, address)].into(), timeouts);
    for _ in 0..2 {
        client.execute(Op::Delete { key: "k".into() }).unwrap_err();
        let lifetime = |_| ended.recv_timeout(Duration::from_secs(5)).unwrap();
        let lifetimes: Vec<Duration> = (0..3).map(lifetime).collect();
        assert!(lifetimes[0] < Duration::from_millis(200), "{lifetimes:?}");
        assert!(lifetimes[1] >= Duration::from_millis(200), "{lifetimes:?}");
        assert!(lifetimes[2] >= Duration::from_millis(400), "{lifetimes:?}");
    }
}
