//! Semantics of each operation and of exactly-once sessions.
use sb_kv::{Command, KvStore, Op, Reply};

fn put(key: &str, value: &str) -> Op {
    Op::Put {
        key: key.into(),
        value: value.into(),
    }
}

fn append(key: &str, value: &str) -> Op {
    Op::Append {
        key: key.into(),
        value: value.into(),
    }
}

fn cas(key: &str, expect: Option<&str>, value: &str) -> Op {
    Op::Cas {
        key: key.into(),
        expect: expect.map(Into::into),
        value: value.into(),
    }
}

fn get(key: &str) -> Op {
    Op::Get { key: key.into() }
}

fn cmd(client: u64, seq: u64, op: Op) -> Command {
    Command { client, seq, op }
}

fn value(v: &str) -> Reply {
    Reply::Value(Some(v.into()))
}

#[test]
fn operations_behave_as_documented() {
    let mut kv = KvStore::default();
    let script = [
        (get("a"), Reply::Value(None)),
        (append("a", "x"), Reply::Done),
        (append("a", "y"), Reply::Done),
        (get("a"), value("xy")),
        (put("a", "z"), Reply::Done),
        (cas("a", None, "no"), Reply::Swapped(false)),
        (cas("a", Some("xy"), "no"), Reply::Swapped(false)),
        (cas("a", Some("z"), "yes"), Reply::Swapped(true)),
        (get("a"), value("yes")),
        (Op::Delete { key: "a".into() }, Reply::Done),
        (Op::Delete { key: "a".into() }, Reply::Done),
        (cas("a", Some(""), "no"), Reply::Swapped(false)),
        (cas("a", None, "new"), Reply::Swapped(true)),
        (get("a"), value("new")),
    ];
    for (seq, (op, reply)) in (1..).zip(script) {
        assert_eq!(kv.apply(&cmd(1, seq, op.clone())), reply, "{op:?}");
    }
    assert_eq!(kv.get("a"), Some("new"));
    assert_eq!(kv.get("b"), None);
    assert_eq!(kv.len(), 1);
    assert!(!kv.is_empty());
}

#[test]
fn read_answers_from_state_without_touching_the_session() {
    let mut kv = KvStore::default();
    kv.apply(&cmd(1, 1, put("a", "1")));
    let before = kv.digest();
    assert_eq!(kv.read(&get("a")), value("1"));
    assert_eq!(kv.read(&get("b")), Reply::Value(None));
    assert_eq!(kv.digest(), before);
}

#[test]
fn a_retry_gets_the_original_reply_and_no_second_effect() {
    let mut kv = KvStore::default();
    let swap = cmd(1, 1, cas("a", None, "x"));
    assert_eq!(kv.apply(&swap), Reply::Swapped(true));
    // Re-evaluated against current state this would be `false`.
    assert_eq!(kv.apply(&swap), Reply::Swapped(true));

    let add = cmd(1, 2, append("a", "y"));
    kv.apply(&add);
    let digest = kv.digest();
    kv.apply(&add);
    assert_eq!(kv.get("a"), Some("xy"));
    assert_eq!(kv.digest(), digest);
}

#[test]
fn a_stale_seq_is_never_applied() {
    let mut kv = KvStore::default();
    kv.apply(&cmd(1, 5, put("a", "new")));
    // A delayed duplicate of an older command surfaces after a newer one.
    assert_eq!(kv.apply(&cmd(1, 4, put("a", "old"))), Reply::Done);
    assert_eq!(kv.get("a"), Some("new"));
    // The session did not move backwards either.
    kv.apply(&cmd(1, 5, put("a", "again")));
    assert_eq!(kv.get("a"), Some("new"));
}

#[test]
fn seq_zero_is_an_ordinary_first_command() {
    let mut kv = KvStore::default();
    kv.apply(&cmd(1, 0, append("a", "x")));
    kv.apply(&cmd(1, 0, append("a", "x")));
    assert_eq!(kv.get("a"), Some("x"));
}

#[test]
fn sessions_are_per_client() {
    let mut kv = KvStore::default();
    kv.apply(&cmd(1, 7, append("a", "1")));
    kv.apply(&cmd(2, 7, append("a", "2")));
    kv.apply(&cmd(2, 1, append("a", "3")));
    assert_eq!(kv.get("a"), Some("12"));
}

#[test]
fn without_dedup_a_retry_is_applied_twice() {
    let mut kv = KvStore::new(false, true);
    let add = cmd(1, 1, append("a", "x"));
    kv.apply(&add);
    kv.apply(&add);
    assert_eq!(kv.get("a"), Some("xx"));
}
