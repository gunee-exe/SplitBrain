//! The JSON shapes web/src/types.ts relies on.
use sb_wasm::calls::{account, bugs, generate, hunt, run, shrink_start, shrink_step};
use serde_json::{json, Value};

fn ask(call: fn(&str) -> Result<String, String>, input: &Value) -> Value {
    let answer = call(&input.to_string()).unwrap();
    serde_json::from_str(&answer).unwrap()
}

#[test]
fn seeds_survive_as_strings() {
    let last = u64::MAX.to_string();
    let scenario = ask(generate, &json!({"seed": last, "bugs": []}));
    assert_eq!(scenario["seed"], last.as_str());
    let hunted = ask(hunt, &json!({"bugs": [], "from": last, "count": 5}));
    assert_eq!(
        hunted,
        json!({"tried": 1, "found": null, "rule": null}),
        "there is one seed left"
    );
}

#[test]
fn hunt_run_and_shrink_agree() {
    let bugs = json!(["quorum-off-by-one"]);
    let hunted = ask(hunt, &json!({"bugs": bugs, "from": "0", "count": 1000}));
    let found = &hunted["found"];
    let from_seed = ask(generate, &json!({"seed": found["seed"], "bugs": bugs}));
    assert_eq!(*found, from_seed);
    assert_eq!(ask(run, found)["violation"]["rule"], hunted["rule"]);

    let start = ask(shrink_start, &json!({"scenario": found}));
    assert_eq!(start["scenario"], *found);
    assert_eq!((&start["done"], &start["runs"]), (&json!(false), &json!(1)));
    let end = loop {
        let step = ask(shrink_step, &json!({"budget": 200}));
        if step["done"] == true {
            break step;
        }
    };
    assert_eq!(
        end["size"]["faults"],
        end["scenario"]["faults"].as_array().unwrap().len()
    );
    assert_eq!(
        ask(run, &end["scenario"])["violation"]["rule"],
        hunted["rule"]
    );
}

#[test]
fn mistakes_are_reported() {
    let healthy = ask(generate, &json!({"seed": "5", "bugs": []}));
    for (call, input, hint) in [
        (
            generate as fn(&str) -> _,
            json!({"seed": 5, "bugs": []}),
            "string",
        ),
        (generate, json!({"seed": "-1", "bugs": []}), "not a seed"),
        (generate, json!({"seed": "1", "bugs": ["x"]}), "unknown bug"),
        (hunt, json!({"bugs": [], "from": "0"}), "count"),
        (run, json!({"seed": "1"}), "nodes"),
        (shrink_step, json!({"budget": 1}), "no shrink in progress"),
        (shrink_start, json!({"scenario": healthy}), "breaks no rule"),
    ] {
        let message = call(&input.to_string()).unwrap_err();
        assert!(message.contains(hint), "{input}: {message}");
    }
}

#[test]
fn lists_every_bug() {
    let all: Value = serde_json::from_str(&bugs("").unwrap()).unwrap();
    assert_eq!(all.as_array().unwrap().len(), 14);
    assert!(all[0]["name"].is_string() && all[0]["describe"].is_string());
}

#[test]
fn an_account_tells_the_run_line_by_line() {
    let bugs = json!(["quorum-off-by-one"]);
    let found = &ask(hunt, &json!({"bugs": bugs, "from": "0", "count": 1000}))["found"];
    let violation = &ask(run, found)["violation"];
    let told = ask(account, found);
    assert!(told["setting"].as_str().unwrap().contains("node"));
    let beats = told["beats"].as_array().unwrap();
    let last = beats.last().unwrap();
    assert_eq!(last["t"], violation["t"]);
    assert_eq!(last["nodes"], violation["nodes"]);
    assert_eq!(
        (&last["kind"], &last["weight"]),
        (&json!("violation"), &json!("broken"))
    );
    assert!(beats
        .iter()
        .any(|b| b["kind"] == "leader" && b["weight"] == "turn"));
    assert!(beats
        .iter()
        .all(|b| b["text"].is_string() && b["op"].is_null() | b["op"].is_u64()));
}
