use sb_kv::{Op, Reply};
use sb_server::args::{parse_addresses, Addresses, Flags};
use sb_server::bench::{self, Load};
use sb_server::client::{Client, Timeouts};
use sb_server::protocol::Status;
use std::io::Write;
use std::process::ExitCode;
use std::time::Duration;

const USAGE: &str = "\
usage: sb-client --peers 1=HOST:PORT,2=HOST:PORT,... [--timeout SECONDS] COMMAND

  get KEY                 prints the value
  put KEY VALUE
  append KEY VALUE
  cas KEY OLD NEW         replaces OLD by NEW
  cas --absent KEY NEW    creates the key
  delete KEY
  status                  what each server says about itself
  add ID                  makes a server started with --join a member
  remove ID
  bench [--clients 16] [--seconds 5] [--value-size 100] [--read-percent 50] [--keys 1000]

Put -- before keys or values that start with dashes.
Exit status: 0 done, 1 key missing or cas not done, 2 bad usage, 3 failed or outcome unknown.";

/// What to print on stdout, and whether the answer was a yes.
type Outcome = (String, bool);

enum Failure {
    Usage(String),
    Failed(String),
}

fn main() -> ExitCode {
    let words: Vec<String> = std::env::args().skip(1).collect();
    if words.iter().any(|word| word == "--help") {
        println!("{USAGE}");
        return ExitCode::SUCCESS;
    }
    match run(words) {
        Ok((text, yes)) => {
            // The command is done, whether or not anyone wants to read about it.
            let _ = std::io::stdout().write_all(text.as_bytes());
            ExitCode::from(u8::from(!yes))
        }
        Err(Failure::Usage(why)) => {
            eprintln!("sb-client: {why}\n\n{USAGE}");
            ExitCode::from(2)
        }
        Err(Failure::Failed(why)) => {
            eprintln!("sb-client: {why}");
            ExitCode::from(3)
        }
    }
}

fn run(words: Vec<String>) -> Result<Outcome, Failure> {
    let flags = Flags::parse(
        words,
        &[
            "--peers",
            "--timeout",
            "--clients",
            "--seconds",
            "--value-size",
            "--read-percent",
            "--keys",
        ],
        &["--absent"],
    )
    .map_err(Failure::Usage)?;
    let servers = flags
        .require::<String>("--peers")
        .and_then(|text| parse_addresses(&text))
        .map_err(Failure::Usage)?;
    let mut timeouts = Timeouts::default();
    if let Some(seconds) = flags.get("--timeout").map_err(Failure::Usage)? {
        timeouts.total = Duration::from_secs(seconds);
    }

    let command: Vec<&str> = flags.positional().iter().map(String::as_str).collect();
    let mut client = Client::new(servers.clone(), timeouts);
    if let Some(op) = data_op(&command, flags.has("--absent")) {
        return client.execute(op).map(describe).map_err(failed);
    }
    match command[..] {
        ["status"] => status(&servers, &client),
        ["add", id] => {
            client.add_member(server_id(id)?).map_err(failed)?;
            Ok((String::new(), true))
        }
        ["remove", id] => {
            client.remove_member(server_id(id)?).map_err(failed)?;
            Ok((String::new(), true))
        }
        ["bench"] => {
            let load = load(&flags).map_err(Failure::Usage)?;
            let report = bench::run(&servers, &load).map_err(failed)?;
            Ok((format!("{load:?}\n{report}\n"), true))
        }
        [] => Err(Failure::Usage("no command".to_owned())),
        _ => Err(Failure::Usage(format!("cannot make sense of {command:?}"))),
    }
}

fn data_op(command: &[&str], absent: bool) -> Option<Op> {
    let key = (*command.get(1)?).to_owned();
    Some(match (command, absent) {
        (["get", _], false) => Op::Get { key },
        (["put", _, value], false) => Op::Put {
            key,
            value: (*value).to_owned(),
        },
        (["append", _, value], false) => Op::Append {
            key,
            value: (*value).to_owned(),
        },
        (["cas", _, old, new], false) => Op::Cas {
            key,
            expect: Some((*old).to_owned()),
            value: (*new).to_owned(),
        },
        (["cas", _, new], true) => Op::Cas {
            key,
            expect: None,
            value: (*new).to_owned(),
        },
        (["delete", _], false) => Op::Delete { key },
        _ => return None,
    })
}

fn describe(reply: Reply) -> Outcome {
    match reply {
        Reply::Value(Some(value)) => (value + "\n", true),
        Reply::Value(None) | Reply::Swapped(false) => (String::new(), false),
        Reply::Done | Reply::Swapped(true) => (String::new(), true),
    }
}

fn status(servers: &Addresses, client: &Client) -> Result<Outcome, Failure> {
    let mut text = String::new();
    let mut any = false;
    for (id, address) in servers {
        let line = match client.status(*id) {
            Ok(status) => {
                any = true;
                describe_status(&status)
            }
            Err(e) => format!("unreachable: {e}"),
        };
        text += &format!("server {id} at {address}: {line}\n");
    }
    Ok((text, any))
}

fn describe_status(s: &Status) -> String {
    let leader = s.leader.map_or("none".to_owned(), |id| id.to_string());
    format!(
        "{:?} term={} leader={leader} commit={} applied={} snapshot={} members={:?}",
        s.role, s.term, s.commit, s.applied, s.snapshot, s.members
    )
}

fn load(flags: &Flags) -> Result<Load, String> {
    Ok(Load {
        clients: flags.get("--clients")?.unwrap_or(16).max(1),
        duration: Duration::from_secs(flags.get("--seconds")?.unwrap_or(5)),
        value_size: flags.get("--value-size")?.unwrap_or(100),
        read_percent: flags.get("--read-percent")?.unwrap_or(50),
        keys: flags.get("--keys")?.unwrap_or(1000).max(1),
    })
}

fn server_id(text: &str) -> Result<u64, Failure> {
    text.parse()
        .map_err(|e| Failure::Usage(format!("server {text}: {e}")))
}

fn failed(error: sb_server::client::Error) -> Failure {
    Failure::Failed(error.to_string())
}
