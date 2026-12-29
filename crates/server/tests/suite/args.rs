use sb_raft::{Bug, BugSet};
use sb_server::args::{Flags, ServerArgs};

fn parse(line: &str) -> Result<ServerArgs, String> {
    ServerArgs::parse(line.split_whitespace().map(str::to_owned))
}

const FOUNDER: &str = "--id 1 --peers 1=h:1,2=h:2,3=h:3 --data /d";

#[test]
fn a_founding_server() {
    let args = parse(FOUNDER).unwrap();
    assert_eq!(args.id, 1);
    assert_eq!(args.peers[&3], "h:3");
    assert_eq!(args.founding().voters, [1, 2, 3].into());
    assert_eq!(args.bugs, BugSet::NONE);
    assert_eq!(args.advertise.as_deref(), Some("h:1"));
    assert!(
        args.listen.starts_with("127.0.0.1:"),
        "there is no authentication, so nothing but localhost by default"
    );
}

#[test]
fn a_joining_server_founds_nothing() {
    let args = parse("--id 4 --peers 1=h:1,2=h:2 --data /d --join --listen 0.0.0.0:9").unwrap();
    assert!(args.founding().voters.is_empty());
    assert_eq!(args.listen, "0.0.0.0:9");
    assert_eq!(args.advertise, None);
}

#[test]
fn mistakes_are_named() {
    for (line, expected) in [
        ("--peers 1=h:1 --data /d", "--id"),
        ("--id 1 --data /d", "--peers"),
        ("--id 1 --peers 1=h:1", "--data"),
        ("--id x --peers 1=h:1 --data /d", "--id"),
        ("--id 0 --peers 0=h:1 --data /d", "0"),
        ("--id 1 --peers 1=h --data /d", "1=h"),
        ("--id 1 --peers 1:h --data /d", "1:h"),
        ("--id 1 --peers 1=h:1,1=h:2 --data /d", "twice"),
        ("--id 4 --peers 1=h:1 --data /d", "--join"),
        ("--id 1 --peers 1=h:1 --data", "--data"),
        ("--id 1 --id 1 --peers 1=h:1 --data /d", "twice"),
        ("--id 1 --peers 1=h:1 --data /d --bug nope", "nope"),
        ("--id 1 --peers 1=h:1 --data /d --frob", "--frob"),
        ("--id 1 --peers 1=h:1 --data /d stray", "stray"),
    ] {
        let error = parse(line).expect_err(line);
        assert!(error.contains(expected), "{line}: {error}");
    }
}

#[test]
fn bugs_can_be_switched_on_for_tests() {
    let args = parse(&format!("{FOUNDER} --bug no-dedup,stale-read")).unwrap();
    assert_eq!(
        args.bugs,
        BugSet::NONE.with(Bug::NoDedup).with(Bug::StaleRead)
    );
}

#[test]
fn two_dashes_end_the_flags() {
    let words = ["--n", "5", "put", "--", "--key", "--n"].map(str::to_owned);
    let flags = Flags::parse(words, &["--n"], &[]).unwrap();
    assert_eq!(flags.get::<u32>("--n").unwrap(), Some(5));
    assert_eq!(flags.positional(), ["put", "--key", "--n"]);
}
