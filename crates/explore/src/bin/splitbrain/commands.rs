//! What each command does. They return whether they got what they are for.
use crate::args::{Command, Options};
use crate::finding::{tell, to_json, write_file, Finding};
use crate::terminal::{say, simulated, Status};
use sb_explore::{decode, hunt, investigate, markdown, measure, Hunt, HuntStats, ZooPlan};
use sb_raft::{Bug, BugSet};
use sb_sim::Scenario;
use serde::Serialize;
use std::io::Read;
use std::time::Instant;

pub type Outcome = Result<bool, String>;

/// Failures shrunk per bug by `zoo`. Shrinking dominates its running time.
const ZOO_SHRINKS: usize = 5;

pub fn execute(command: Command, options: &Options) -> Outcome {
    match command {
        Command::Run => play(&Scenario::generate(options.from, options.bugs), options),
        Command::Replay => play(&load(options)?, options),
        Command::Hunt => hunt_bug(options),
        Command::Shrink => shrink(options),
        Command::Soak => soak(options),
        Command::Zoo => zoo(options),
        Command::Bench => bench(options),
    }
}

/// Reads the scenario operand: `-`, a file, or a link. Files may hold either form too.
fn load(options: &Options) -> Result<Scenario, String> {
    let source = options.scenario.as_deref().unwrap_or("-");
    let text = if source == "-" {
        let mut text = String::new();
        let read = std::io::stdin().read_to_string(&mut text);
        read.map_err(|e| format!("cannot read standard input: {e}"))?;
        text
    } else if source.contains("#s=") || !looks_like_path(source) {
        source.to_owned()
    } else {
        std::fs::read_to_string(source).map_err(|e| format!("cannot read {source}: {e}"))?
    };
    if text.trim_start().starts_with('{') {
        Scenario::from_json(&text).map_err(|e| e.to_string())
    } else {
        decode(&text).map_err(|e| e.to_string())
    }
}

/// Encoded scenarios start with `{"` and never contain a dot or a slash.
fn looks_like_path(source: &str) -> bool {
    !source.starts_with("eyJ") || source.contains(['.', '/'])
}

fn play(scenario: &Scenario, options: &Options) -> Outcome {
    let report = investigate(scenario);
    if options.json {
        say(&format!("{}\n", report.to_json(scenario)));
    } else {
        say(&tell(scenario, &options.web));
    }
    Ok(report.violation.is_none())
}

fn hunt_bug(options: &Options) -> Outcome {
    let count = options.seeds.unwrap_or(1_000_000);
    let started = Instant::now();
    let outcome = search(options, count, "hunting");
    let effort = effort(&outcome.stats, started);
    let Some(found) = outcome.found else {
        if options.json {
            say("null\n");
        } else {
            say(&format!("not found in {effort}\n"));
        }
        return Ok(false);
    };
    if !options.json {
        for bug in options.bugs.iter() {
            say(&format!("bug      {}: {}\n", bug.name(), bug.describe()));
        }
        let rule = found.violation.rule.name();
        say(&format!(
            "broken   {rule}, by seed {} after {effort}\n",
            found.scenario.seed
        ));
    }
    publish(&found.scenario, options)?;
    Ok(true)
}

fn publish(scenario: &Scenario, options: &Options) -> Result<(), String> {
    Finding::new(scenario, options)
        .expect("runs are deterministic, so what failed fails again")
        .publish(options)
}

fn search(options: &Options, count: u64, verb: &str) -> sb_explore::HuntOutcome {
    let status = Status::new();
    let plan = Hunt {
        bugs: options.bugs,
        from: options.from,
        count,
        threads: options.threads,
    };
    let started = Instant::now();
    hunt(&plan, |runs| {
        status.show(|| {
            let rate = runs as f64 / started.elapsed().as_secs_f64();
            format!("{verb}: {runs} of {count} seeds, {rate:.0}/s")
        });
    })
}

/// `113 runs (2.6 min simulated) in 0.1 s`
fn effort(stats: &HuntStats, started: Instant) -> String {
    format!(
        "{} runs ({} simulated) in {:.1} s",
        stats.runs,
        simulated(stats.simulated_us),
        started.elapsed().as_secs_f64()
    )
}

fn shrink(options: &Options) -> Outcome {
    let scenario = load(options)?;
    let Some(finding) = Finding::new(&scenario, options) else {
        eprintln!("splitbrain: nothing to shrink, the scenario breaks no rule");
        return Ok(false);
    };
    finding.publish(options)?;
    Ok(true)
}

fn soak(options: &Options) -> Outcome {
    let started = Instant::now();
    let outcome = search(options, options.seeds.unwrap_or(10_000), "soaking");
    let stats = outcome.stats;
    let Some(found) = outcome.found else {
        if options.json {
            say("null\n");
        } else {
            let rate = stats.events as f64 / started.elapsed().as_secs_f64() / 1e6;
            say(&format!(
                "no rule violated in {}, {rate:.1} M events/s\n",
                effort(&stats, started)
            ));
        }
        if stats.unverified > 0 {
            eprintln!(
                "splitbrain: {} histories were too tangled to verify",
                stats.unverified
            );
        }
        return Ok(stats.unverified == 0);
    };
    let seed = found.scenario.seed;
    eprintln!(
        "splitbrain: VIOLATION without any planted bug: seed {seed} breaks {} after {}",
        found.violation.rule.name(),
        effort(&stats, started)
    );
    // Nobody may be watching a soak, so the evidence goes to a file in any case.
    let mut options = options.clone();
    options
        .out
        .get_or_insert_with(|| format!("splitbrain-seed-{seed}.json"));
    publish(&found.scenario, &options)?;
    Ok(false)
}

fn zoo(options: &Options) -> Outcome {
    let plan = ZooPlan {
        hunts: options.hunts,
        shrinks: ZOO_SHRINKS,
        max_seeds: options.seeds.unwrap_or(200_000),
        threads: options.threads,
    };
    let status = Status::new();
    let bugs = Bug::ALL
        .iter()
        .filter(|&&b| options.bugs.is_empty() || options.bugs.has(b));
    let rows: Vec<_> = bugs
        .map(|&bug| {
            status.show(|| format!("measuring {}", bug.name()));
            measure(bug, &plan)
        })
        .collect();
    drop(status);
    if let Some(path) = &options.out {
        write_file(path, &to_json(&rows))?;
    }
    if options.json {
        say(&format!("{}\n", to_json(&rows)));
    } else {
        say(&markdown(&rows));
    }
    Ok(rows.iter().all(|row| row.found == row.hunts))
}

#[derive(Serialize)]
struct Speed {
    threads: usize,
    runs: u64,
    events: u64,
    seconds: f64,
    runs_per_s: f64,
    events_per_s: f64,
    /// Simulated seconds per real second.
    speedup: f64,
}

/// Runs the correct implementation, first on one thread and then on all.
fn bench(options: &Options) -> Outcome {
    let count = options.seeds.unwrap_or(2_000);
    let measure = |threads| {
        let plan = Hunt {
            bugs: BugSet::NONE,
            from: 0,
            count,
            threads,
        };
        let started = Instant::now();
        let stats = hunt(&plan, |_| {}).stats;
        let seconds = started.elapsed().as_secs_f64();
        Speed {
            threads,
            runs: stats.runs,
            events: stats.events,
            seconds,
            runs_per_s: stats.runs as f64 / seconds,
            events_per_s: stats.events as f64 / seconds,
            speedup: stats.simulated_us as f64 / 1e6 / seconds,
        }
    };
    let mut speeds = vec![measure(1)];
    if options.threads > 1 {
        speeds.push(measure(options.threads));
    }
    if options.json {
        say(&format!("{}\n", to_json(&speeds)));
        return Ok(true);
    }
    say("| threads | runs/s | events/s | simulated : real time |\n|--:|--:|--:|--:|\n");
    for s in &speeds {
        say(&format!(
            "| {} | {:.0} | {:.2} M | {:.0} : 1 |\n",
            s.threads,
            s.runs_per_s,
            s.events_per_s / 1e6,
            s.speedup
        ));
    }
    Ok(true)
}
