//! The command line: what exists, what it accepts, and its help.
use sb_raft::{Bug, BugSet};
use std::fmt::Write;

/// Everything an option can set. Each command accepts only the options it lists.
#[derive(Clone, Debug)]
pub struct Options {
    pub bugs: BugSet,
    pub from: u64,
    pub seeds: Option<u64>,
    pub hunts: usize,
    pub threads: usize,
    pub out: Option<String>,
    pub web: String,
    pub json: bool,
    pub no_shrink: bool,
    /// The scenario to read, for commands that take one.
    pub scenario: Option<String>,
}

impl Default for Options {
    fn default() -> Self {
        Options {
            bugs: BugSet::NONE,
            from: 0,
            seeds: None,
            hunts: 11,
            threads: std::thread::available_parallelism().map_or(1, |n| n.get()),
            out: None,
            web: "http://localhost:5173/".to_owned(),
            json: false,
            no_shrink: false,
            scenario: None,
        }
    }
}

struct Flag {
    name: &'static str,
    /// Placeholder for its value; empty if it takes none.
    value: &'static str,
    help: &'static str,
    set: fn(&mut Options, &str) -> Result<(), String>,
}

const FLAGS: &[Flag] = &[
    Flag {
        name: "--bug",
        value: "NAME",
        help: "switch on a planted bug (repeatable; see `splitbrain help bugs`)",
        set: |o, v| {
            let bug = Bug::from_name(v)
                .ok_or_else(|| format!("no bug is called {v:?}; see `splitbrain help bugs`"))?;
            o.bugs = o.bugs.with(bug);
            Ok(())
        },
    },
    Flag {
        name: "--seed",
        value: "N",
        help: "the seed to run (default 0)",
        set: |o, v| number(v).map(|n| o.from = n),
    },
    Flag {
        name: "--from",
        value: "N",
        help: "first seed (default 0)",
        set: |o, v| number(v).map(|n| o.from = n),
    },
    Flag {
        name: "--seeds",
        value: "N",
        help: "how many seeds to try at most",
        set: |o, v| at_least_one(v).map(|n| o.seeds = Some(n)),
    },
    Flag {
        name: "--hunts",
        value: "N",
        help: "independent hunts per bug to take medians over (default 11)",
        set: |o, v| at_least_one(v).map(|n| o.hunts = n as usize),
    },
    Flag {
        name: "--threads",
        value: "N",
        help: "worker threads (default: all cores); never changes the result",
        set: |o, v| at_least_one(v).map(|n| o.threads = n as usize),
    },
    Flag {
        name: "--no-shrink",
        value: "",
        help: "report the failure as found",
        set: |o, _| {
            o.no_shrink = true;
            Ok(())
        },
    },
    Flag {
        name: "--out",
        value: "FILE",
        help: "also write the resulting JSON (scenario or measurements) to a file",
        set: |o, v| {
            o.out = Some(v.to_owned());
            Ok(())
        },
    },
    Flag {
        name: "--web",
        value: "URL",
        help: "base of the printed links (default http://localhost:5173/, the dev server)",
        set: |o, v| {
            o.web = v.to_owned();
            Ok(())
        },
    },
    Flag {
        name: "--json",
        value: "",
        help: "print JSON instead of text",
        set: |o, _| {
            o.json = true;
            Ok(())
        },
    },
];

fn number(text: &str) -> Result<u64, String> {
    text.replace('_', "")
        .parse()
        .map_err(|_| format!("{text:?} is not a number between 0 and 2^64-1"))
}

fn at_least_one(text: &str) -> Result<u64, String> {
    match number(text)? {
        0 => Err("must be at least 1".to_owned()),
        n => Ok(n),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Command {
    Run,
    Hunt,
    Shrink,
    Replay,
    Soak,
    Zoo,
    Bench,
}

struct Manual {
    command: Command,
    name: &'static str,
    /// Whether it reads a scenario.
    takes_scenario: bool,
    flags: &'static [&'static str],
    summary: &'static str,
    exit: &'static str,
}

const COMMANDS: &[Manual] = &[
    Manual {
        command: Command::Hunt,
        name: "hunt",
        takes_scenario: false,
        flags: &[
            "--bug",
            "--from",
            "--seeds",
            "--threads",
            "--no-shrink",
            "--out",
            "--web",
            "--json",
        ],
        summary: "find a seed that exposes a planted bug, shrink it and explain it",
        exit: "0 if found, 1 if not",
    },
    Manual {
        command: Command::Run,
        name: "run",
        takes_scenario: false,
        flags: &["--seed", "--bug", "--web", "--json"],
        summary: "run the random scenario of one seed",
        exit: "0 if every rule held, 1 if not",
    },
    Manual {
        command: Command::Replay,
        name: "replay",
        takes_scenario: true,
        flags: &["--web", "--json"],
        summary: "run a given scenario and explain what happened",
        exit: "0 if every rule held, 1 if not",
    },
    Manual {
        command: Command::Shrink,
        name: "shrink",
        takes_scenario: true,
        flags: &["--out", "--web", "--json"],
        summary: "reduce a failing scenario to a small one that breaks the same rule",
        exit: "0 if it fails and was shrunk, 1 if it does not fail",
    },
    Manual {
        command: Command::Soak,
        name: "soak",
        takes_scenario: false,
        flags: &["--from", "--seeds", "--threads", "--out", "--web", "--json"],
        summary: "try to break the correct implementation (default 10000 seeds)",
        exit: "0 if every rule held and every history was verified, 1 if not",
    },
    Manual {
        command: Command::Zoo,
        name: "zoo",
        takes_scenario: false,
        flags: &[
            "--bug",
            "--hunts",
            "--seeds",
            "--threads",
            "--out",
            "--json",
        ],
        summary: "measure how long each planted bug takes to find and how small it gets",
        exit: "0 if every hunt succeeded, 1 if not",
    },
    Manual {
        command: Command::Bench,
        name: "bench",
        takes_scenario: false,
        flags: &["--seeds", "--threads", "--json"],
        summary: "measure simulation speed (default 2000 seeds)",
        exit: "0",
    },
];

#[derive(Debug)]
pub enum Request {
    Do(Command, Box<Options>),
    /// Text the user asked to see.
    Show(String),
}

/// Errors are complete messages for the user.
pub fn parse(args: impl IntoIterator<Item = String>) -> Result<Request, String> {
    let mut args = args.into_iter();
    let name = match args.next().as_deref() {
        None | Some("-h" | "--help") => return Ok(Request::Show(overview())),
        Some("help") => {
            let topic = args.next();
            return help(topic.as_deref()).map(Request::Show);
        }
        Some("-V" | "--version") => {
            let version = concat!("splitbrain ", env!("CARGO_PKG_VERSION"), "\n");
            return Ok(Request::Show(version.to_owned()));
        }
        Some(name) => name.to_owned(),
    };
    let manual = find(&name)?;
    let mut options = Options::default();
    while let Some(arg) = args.next() {
        if arg == "-h" || arg == "--help" {
            return Ok(Request::Show(describe(manual)));
        }
        if !arg.starts_with("--") {
            if !manual.takes_scenario || options.scenario.is_some() {
                return Err(format!("{name} does not know what to do with {arg:?}"));
            }
            options.scenario = Some(arg);
            continue;
        }
        let (flag, inline) = match arg.split_once('=') {
            Some((flag, value)) => (flag, Some(value.to_owned())),
            None => (arg.as_str(), None),
        };
        let flag = FLAGS
            .iter()
            .find(|f| f.name == flag && manual.flags.contains(&f.name))
            .ok_or_else(|| format!("{name} has no option {flag}; see `splitbrain help {name}`"))?;
        let value = match (flag.value.is_empty(), inline) {
            (true, Some(_)) => return Err(format!("{} takes no value", flag.name)),
            (true, None) => String::new(),
            (false, Some(value)) => value,
            (false, None) => args
                .next()
                .ok_or_else(|| format!("{} needs a value: {}", flag.name, flag.value))?,
        };
        (flag.set)(&mut options, &value).map_err(|e| format!("{}: {e}", flag.name))?;
    }
    if manual.takes_scenario && options.scenario.is_none() {
        return Err(format!(
            "{name} needs a scenario: a JSON file, a link, or - for standard input"
        ));
    }
    if manual.command == Command::Hunt && options.bugs.is_empty() {
        return Err(
            "hunt needs --bug NAME (see `splitbrain help bugs`); to look for bugs nobody planted, use soak"
                .to_owned(),
        );
    }
    Ok(Request::Do(manual.command, Box::new(options)))
}

fn find(name: &str) -> Result<&'static Manual, String> {
    COMMANDS
        .iter()
        .find(|c| c.name == name)
        .ok_or_else(|| format!("there is no command {name:?}; see `splitbrain help`"))
}

fn help(topic: Option<&str>) -> Result<String, String> {
    match topic {
        None => Ok(overview()),
        Some("bugs") => Ok(bugs()),
        Some(name) => find(name).map(describe),
    }
}

fn overview() -> String {
    let mut text = String::from(
        "splitbrain: hunts for consensus bugs in a deterministic simulation of a Raft cluster\n\n\
         usage: splitbrain <command> [options]\n\n",
    );
    for c in COMMANDS {
        let _ = writeln!(text, "  {:<8} {}", c.name, c.summary);
    }
    text.push_str(
        "\n  help <command>   options and exit codes of a command\n\
         \x20 help bugs        the bugs that can be planted\n\n\
         Exit codes: 0 the command got what it is for, 1 it did not, 2 it was used wrongly.\n\n\
         start with: splitbrain hunt --bug stale-read\n",
    );
    text
}

fn describe(c: &Manual) -> String {
    let operand = if c.takes_scenario { " <scenario>" } else { "" };
    let mut text = format!(
        "splitbrain {}: {}\n\nusage: splitbrain {}{operand} [options]\n\n",
        c.name, c.summary, c.name
    );
    if c.takes_scenario {
        text.push_str(
            "  <scenario>       a JSON file, a link from the web page, or - for standard input\n",
        );
    }
    for flag in FLAGS.iter().filter(|f| c.flags.contains(&f.name)) {
        let usage = format!("{} {}", flag.name, flag.value);
        let _ = writeln!(text, "  {usage:<16} {}", flag.help);
    }
    let _ = writeln!(text, "\nexit code: {}; 2 if used wrongly", c.exit);
    text
}

fn bugs() -> String {
    let mut text = String::from("Bugs that can be planted with --bug:\n\n");
    for bug in Bug::ALL {
        let _ = writeln!(text, "  {:<24} {}", bug.name(), bug.describe());
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parsed(line: &str) -> Result<Request, String> {
        parse(line.split_whitespace().map(str::to_owned))
    }

    fn options(line: &str) -> Options {
        match parsed(line) {
            Ok(Request::Do(_, options)) => *options,
            other => panic!("{line}: {other:?}"),
        }
    }

    #[test]
    fn options_can_be_spelled_both_ways() {
        let a = options("hunt --bug stale-read --bug no-dedup --from 1_000 --seeds=5");
        assert_eq!((a.from, a.seeds), (1_000, Some(5)));
        assert_eq!(a.bugs.iter().count(), 2);
        assert_eq!(options("run --seed 18446744073709551615").from, u64::MAX);
        assert_eq!(options("replay -").scenario.as_deref(), Some("-"));
    }

    #[test]
    fn mistakes_are_explained() {
        for (line, hint) in [
            ("dance", "no command \"dance\""),
            ("hunt", "--bug NAME"),
            ("hunt --bug nope", "help bugs"),
            ("hunt --bug", "needs a value"),
            ("run --seeds 5", "no option --seeds"),
            ("run extra", "\"extra\""),
            ("run --seed x", "not a number"),
            ("run --json=1", "takes no value"),
            ("soak --threads 0", "at least 1"),
            ("replay", "needs a scenario"),
            ("replay a b", "\"b\""),
        ] {
            let message = parsed(line).expect_err(line);
            assert!(message.contains(hint), "{line}: {message}");
        }
    }

    #[test]
    fn every_listed_option_exists() {
        for name in COMMANDS.iter().flat_map(|c| c.flags) {
            assert!(FLAGS.iter().any(|f| f.name == *name), "{name}");
        }
    }
}
