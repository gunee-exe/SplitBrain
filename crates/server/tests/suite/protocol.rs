use sb_kv::{Command, Op, Reply};
use sb_raft::{Message, Role};
use sb_server::protocol::{Answer, Call, Greeting, Hello, Request, Response, Status, Wire};
use std::fmt::Debug;

/// Everything decodes to itself, and nothing shorter or longer decodes at all.
fn check<T: Wire + PartialEq + Debug>(value: T) {
    let bytes = value.encode();
    assert_eq!(T::decode(&bytes).unwrap(), value);
    for cut in 0..bytes.len() {
        assert!(T::decode(&bytes[..cut]).is_err(), "{value:?} cut at {cut}");
    }
    let mut longer = bytes;
    longer.push(0);
    assert!(T::decode(&longer).is_err(), "{value:?} with a byte more");
}

fn command() -> Command {
    Command {
        client: 9,
        seq: 2,
        op: Op::Cas {
            key: "k".into(),
            expect: None,
            value: "v".into(),
        },
    }
}

#[test]
fn handshakes() {
    check(Hello::Client);
    check(Hello::Peer {
        from: 1,
        to: 2,
        advertise: "host:7000".into(),
    });
    check(Greeting::Welcome { id: 3 });
    check(Greeting::Refused("no".into()));
}

#[test]
fn requests_and_responses() {
    for call in [
        Call::Execute(command()),
        Call::Status,
        Call::AddMember(4),
        Call::RemoveMember(5),
    ] {
        check(Request { req: 77, call });
    }
    let status = Status {
        id: 1,
        role: Role::PreCandidate,
        term: 2,
        leader: None,
        commit: 3,
        applied: 4,
        snapshot: 5,
        members: vec![1, 2, 3],
    };
    for answer in [
        Answer::Done(Reply::Value(Some("v".into()))),
        Answer::NotLeader { hint: Some(2) },
        Answer::NotLeader { hint: None },
        Answer::Busy,
        Answer::Refused("why".into()),
        Answer::Status(status.clone()),
    ] {
        check(Response { req: 77, answer });
    }
    for role in [Role::Follower, Role::Candidate, Role::Leader] {
        let answer = Answer::Status(Status {
            role,
            ..status.clone()
        });
        check(Response { req: 77, answer });
    }
}

#[test]
fn raft_messages() {
    check(Message::VoteReply {
        term: 1,
        granted: true,
        pre: false,
    });
}

/// Someone else's protocol, or a browser, must be told apart before its bytes mean anything.
#[test]
fn strangers_are_recognised() {
    assert!(Hello::decode(b"GET / HTTP/1.1\r\n").is_err());
    let mut other_version = Hello::Client.encode();
    other_version[4] += 1;
    assert!(Hello::decode(&other_version).is_err());
}

#[test]
fn garbage_never_panics() {
    let valid = Request {
        req: 1,
        call: Call::Execute(command()),
    }
    .encode();
    for at in 0..valid.len() {
        for byte in 0..=255 {
            let mut bytes = valid.clone();
            bytes[at] = byte;
            let _ = Hello::decode(&bytes);
            let _ = Request::decode(&bytes);
            let _ = Response::decode(&bytes);
            let _ = Message::decode(&bytes);
        }
    }
}
