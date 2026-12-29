//! One function per exported call. Errors are sentences for the user.
use sb_explore::{hunt as search, investigate, story, Hunt, Shrinker, Size};
use sb_raft::{Bug, BugSet};
use sb_sim::{Rule, Scenario};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use std::cell::RefCell;

pub type Answer = Result<String, String>;

thread_local! {
    /// The shrink in progress. A page shrinks one scenario at a time.
    static SHRINKER: RefCell<Option<Shrinker>> = const { RefCell::new(None) };
}

fn parse<T: DeserializeOwned>(json: &str) -> Result<T, String> {
    serde_json::from_str(json).map_err(|e| e.to_string())
}

fn to_json(value: &impl Serialize) -> String {
    serde_json::to_string(value).expect("plain data serialises")
}

fn bug_set(names: &[String]) -> Result<BugSet, String> {
    let parse = |name: &String| Bug::from_name(name).ok_or(format!("unknown bug {name:?}"));
    names.iter().map(parse).collect()
}

/// JavaScript numbers cannot hold every u64, so seeds are strings.
fn seed(text: &str) -> Result<u64, String> {
    text.parse().map_err(|_| format!("not a seed: {text:?}"))
}

pub fn generate(input: &str) -> Answer {
    #[derive(Deserialize)]
    struct Input {
        seed: String,
        bugs: Vec<String>,
    }
    let input: Input = parse(input)?;
    Ok(Scenario::generate(seed(&input.seed)?, bug_set(&input.bugs)?).to_json())
}

pub fn run(input: &str) -> Answer {
    let scenario = Scenario::from_json(input).map_err(|e| e.to_string())?;
    Ok(investigate(&scenario).to_json(&scenario))
}

/// Retells the run of a scenario, see [`sb_explore::Story`].
pub fn account(input: &str) -> Answer {
    let scenario = Scenario::from_json(input).map_err(|e| e.to_string())?;
    Ok(to_json(&story(&scenario, &investigate(&scenario))))
}

pub fn hunt(input: &str) -> Answer {
    #[derive(Deserialize)]
    struct Input {
        bugs: Vec<String>,
        from: String,
        count: u64,
    }
    #[derive(Serialize)]
    struct Output {
        tried: u64,
        found: Option<Scenario>,
        rule: Option<Rule>,
    }
    let input: Input = parse(input)?;
    let outcome = search(
        &Hunt {
            bugs: bug_set(&input.bugs)?,
            from: seed(&input.from)?,
            count: input.count,
            threads: 1,
        },
        |_| {},
    );
    let (found, rule) = outcome
        .found
        .map(|f| (f.scenario, f.violation.rule))
        .unzip();
    Ok(to_json(&Output {
        tried: outcome.stats.runs,
        found,
        rule,
    }))
}

pub fn shrink_start(input: &str) -> Answer {
    #[derive(Deserialize)]
    struct Input {
        scenario: Scenario,
    }
    let input: Input = parse(input)?;
    let mut shrinker =
        Shrinker::new(&input.scenario).ok_or("nothing to shrink: this scenario breaks no rule")?;
    let progress = advance(&mut shrinker, 0);
    SHRINKER.set(Some(shrinker));
    Ok(progress)
}

pub fn shrink_step(input: &str) -> Answer {
    #[derive(Deserialize)]
    struct Input {
        budget: u64,
    }
    let input: Input = parse(input)?;
    SHRINKER.with_borrow_mut(|shrinker| {
        let shrinker = shrinker.as_mut().ok_or("no shrink in progress")?;
        Ok(advance(shrinker, input.budget))
    })
}

fn advance(shrinker: &mut Shrinker, budget: u64) -> String {
    #[derive(Serialize)]
    struct Output<'a> {
        done: bool,
        scenario: &'a Scenario,
        runs: u64,
        size: Size,
    }
    let progress = shrinker.step(budget);
    to_json(&Output {
        done: progress.done,
        scenario: shrinker.best(),
        runs: progress.runs,
        size: progress.size,
    })
}

/// Takes no input; whatever is passed is ignored.
pub fn bugs(_input: &str) -> Answer {
    #[derive(Serialize)]
    struct Output {
        name: &'static str,
        describe: &'static str,
    }
    let all: Vec<_> = Bug::ALL
        .iter()
        .map(|bug| Output {
            name: bug.name(),
            describe: bug.describe(),
        })
        .collect();
    Ok(to_json(&all))
}
