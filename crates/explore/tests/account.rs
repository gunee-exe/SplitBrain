//! The story told about a run must contain what an engineer needs and nothing that misleads.
mod common;

use common::find;
use sb_explore::{account, investigate, shrink, story, verdict, Kind, Weight};
use sb_raft::{Bug, BugSet};
use sb_sim::Scenario;

fn story_of(bug: Bug) -> (Scenario, String) {
    let shrunk = shrink(&find(bug, 0).scenario, |_| {}).unwrap();
    let report = investigate(&shrunk);
    let story = account(&shrunk, &report);
    (shrunk, story)
}

#[test]
fn a_lost_write_can_be_followed_from_log_to_crash_to_verdict() {
    let (_, story) = story_of(Bug::SkipFsync);
    let position = |needle: &str| {
        story
            .find(needle)
            .unwrap_or_else(|| panic!("{needle:?} is not in\n{story}"))
    };
    let leads = position("becomes leader of term 1");
    let crash = position("loses power");
    let restart = position("restarts in term");
    let verdict = position("✗ leader-completeness violated");
    assert!(
        leads < crash && crash < restart && restart < verdict,
        "{story}"
    );
}

#[test]
fn contradicting_operations_are_told_with_their_answers() {
    let (shrunk, story) = story_of(Bug::NoDedup);
    let report = investigate(&shrunk);
    let violation = report.violation.as_ref().unwrap();
    for op in report
        .history
        .iter()
        .filter(|op| violation.ops.contains(&op.id))
    {
        let asks = format!("client {} asks n", op.client);
        assert!(story.contains(&asks), "{asks:?} is not in\n{story}");
        if op.done.is_some() {
            let answered = format!("answers client {}'s", op.client);
            assert!(story.contains(&answered), "{answered:?} is not in\n{story}");
        }
    }
    assert!(story.trim_end().ends_with("✗ linearizability violated"));
    assert!(verdict(&report).contains(&violation.detail));
}

#[test]
fn a_long_run_is_abridged_and_a_healthy_one_has_no_verdict_line() {
    let scenario = Scenario::generate(3, BugSet::NONE);
    let report = investigate(&scenario);
    let story = account(&scenario, &report);
    assert!(!story.contains('✗'), "{story}");
    assert_eq!(verdict(&report), "no rule violated");

    // Everything at once, so there is a lot to tell.
    let busy = (0..200)
        .map(|seed| Scenario::generate(seed, BugSet::NONE.with(Bug::TruncateAlways)))
        .map(|s| account(&s, &investigate(&s)))
        .find(|story| story.contains("more events"))
        .expect("some of them are long");
    assert!(busy.lines().count() <= 50, "{busy}");
}

#[test]
fn a_story_carries_what_a_page_needs_to_point_at_things() {
    let (shrunk, text) = story_of(Bug::ForgetVote);
    let report = investigate(&shrunk);
    let violation = report.violation.as_ref().unwrap();
    let told = story(&shrunk, &report);

    let end = told.beats.last().unwrap();
    assert_eq!((end.kind, end.weight), (Kind::Violation, Weight::Broken));
    assert_eq!((end.t, &end.nodes), (violation.t, &violation.nodes));
    assert!(told.beats.is_sorted_by_key(|b| b.t));

    // Every fault that began, and every leader, is a turning point.
    let turns = |kind| {
        told.beats
            .iter()
            .filter(move |b| b.kind == kind && b.weight == Weight::Turn)
    };
    assert!(turns(Kind::Fault).count() >= 1);
    assert!(turns(Kind::Leader).count() >= 2, "{text}");
    for beat in turns(Kind::Leader) {
        assert!(beat.text.starts_with(&format!("n{}", beat.nodes[0])));
    }
    // The command line tells the same story.
    if told.beats.len() < 40 {
        for beat in &told.beats {
            assert!(
                text.contains(&beat.text),
                "{:?} is not in\n{text}",
                beat.text
            );
        }
    }
}

#[test]
fn the_operations_of_a_story_can_be_looked_up() {
    let (shrunk, _) = story_of(Bug::NoDedup);
    let report = investigate(&shrunk);
    let told = story(&shrunk, &report);
    let mentioned: std::collections::BTreeSet<u64> =
        told.beats.iter().filter_map(|b| b.op).collect();
    let involved = report.violation.unwrap().ops.into_iter().collect();
    assert_eq!(mentioned, involved);
}
