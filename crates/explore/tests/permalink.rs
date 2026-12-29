//! `golden/permalink.json` is shared with `scripts/permalink-compat.mjs`, which holds the web
//! page's codec to it.
use sb_explore::{decode, encode, permalink, BadLink};
use sb_raft::{Bug, BugSet};
use sb_sim::Scenario;

const GOLDEN: &str = include_str!("golden/permalink.json");

fn golden() -> (String, Scenario) {
    let golden: serde_json::Value = serde_json::from_str(GOLDEN).unwrap();
    let scenario = Scenario::from_json(&golden["scenario"].to_string()).unwrap();
    (golden["payload"].as_str().unwrap().to_owned(), scenario)
}

#[test]
fn matches_the_golden_link() {
    let (payload, scenario) = golden();
    assert_eq!(encode(&scenario), payload);
    assert_eq!(decode(&payload), Ok(scenario));
}

#[test]
fn round_trips_whatever_is_generated() {
    let all: BugSet = Bug::ALL.iter().copied().collect();
    for seed in (0..300).chain([u64::MAX]) {
        let scenario = Scenario::generate(seed, all);
        let link = encode(&scenario);
        assert!(link
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b)));
        assert_eq!(decode(&link), Ok(scenario));
    }
}

#[test]
fn accepts_links_as_people_paste_them() {
    let (payload, scenario) = golden();
    let link = permalink("https://example.org/splitbrain/", &scenario);
    assert_eq!(link, format!("https://example.org/splitbrain/#s={payload}"));
    for pasted in [
        link.clone(),
        format!("  {link}\n"),
        format!("{link}&t=1234"),
        format!("#t=5&s={payload}"),
        format!("{payload}=="),
    ] {
        assert_eq!(decode(&pasted).as_ref(), Ok(&scenario), "{pasted}");
    }
}

#[test]
fn says_what_is_wrong_with_a_bad_link() {
    let (payload, _) = golden();
    assert_eq!(decode("%%%"), Err(BadLink::Damaged));
    assert_eq!(decode("_-8"), Err(BadLink::Damaged), "not UTF-8");
    assert!(decode(&payload[..payload.len() - 8]).is_err());
    let only_a_seed = "eyJzZWVkIjoiMSJ9"; // {"seed":"1"}
    let message = decode(only_a_seed).unwrap_err().to_string();
    assert!(message.contains("nodes"), "{message}");
}
