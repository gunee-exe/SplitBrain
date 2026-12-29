use sb_kv::Op;
use sb_server::client::{Client, Error, Timeouts};
use sb_server::protocol::{receive, send, Greeting, Hello, Request};
use std::net::TcpListener;
use std::thread;
use std::time::Duration;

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
