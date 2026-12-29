//! A failing scenario on its way to the reader: shrunk, explained and ready to be replayed.
use crate::args::Options;
use crate::terminal::{say, Status};
use sb_explore::{account, encode, investigate, permalink, verdict, Shrinker, Size};
use sb_sim::Scenario;
use serde::Serialize;
use std::fmt::Write;

#[derive(Serialize)]
pub struct Finding<'a> {
    rule: &'static str,
    /// About the shrunk scenario, as is everything below it.
    detail: String,
    found: &'a Scenario,
    shrunk: Scenario,
    size: Size,
    shrink_runs: u64,
    link: String,
}

impl<'a> Finding<'a> {
    /// `None` if the scenario breaks no rule.
    pub fn new(found: &'a Scenario, options: &Options) -> Option<Self> {
        let mut shrinker = Shrinker::new(found)?;
        let status = Status::new();
        let mut progress = shrinker.step(0);
        while !options.no_shrink && !progress.done {
            progress = shrinker.step(50);
            status.show(|| format!("shrinking: {} runs, {}", progress.runs, progress.size));
        }
        drop(status);
        let shrunk = shrinker.best().clone();
        let violation = investigate(&shrunk).violation?;
        Some(Finding {
            rule: violation.rule.name(),
            detail: violation.detail,
            found,
            size: progress.size,
            shrink_runs: progress.runs,
            link: permalink(&options.web, &shrunk),
            shrunk,
        })
    }

    /// Prints the finding, and writes the shrunk scenario to `--out` if given.
    pub fn publish(&self, options: &Options) -> Result<(), String> {
        if let Some(path) = &options.out {
            write_file(path, &self.shrunk.to_json())?;
        }
        if options.json {
            say(&format!("{}\n", to_json(self)));
            return Ok(());
        }
        let mut text = String::new();
        if self.shrunk != *self.found {
            let _ = writeln!(text, "found    {}", Size::of(self.found));
            let _ = writeln!(text, "shrunk   {}   ({} runs)", self.size, self.shrink_runs);
        }
        text.push('\n');
        text.push_str(&tell(&self.shrunk, &options.web));
        if let Some(path) = &options.out {
            let _ = writeln!(text, "file     {path}");
        }
        say(&text);
        Ok(())
    }
}

/// Runs a scenario and tells the whole story, with ways to see it again.
pub fn tell(scenario: &Scenario, web: &str) -> String {
    let report = investigate(scenario);
    format!(
        "{}\n{}\n\nreplay   splitbrain replay {}\nwatch    {}\n",
        account(scenario, &report),
        verdict(&report),
        encode(scenario),
        permalink(web, scenario),
    )
}

pub fn write_file(path: &str, text: &str) -> Result<(), String> {
    std::fs::write(path, format!("{text}\n")).map_err(|e| format!("cannot write {path}: {e}"))
}

pub fn to_json(value: &impl Serialize) -> String {
    serde_json::to_string(value).expect("plain data serialises")
}
