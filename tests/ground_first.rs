//! What an agent must do first (Carbon Forge ADR-0249 D3): until the first
//! tool has answered, at the start and after every compaction, the agent's
//! other calls are held.

use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};

use carbon_cli::ground_first::{GroundFirst, Started};
use serde_json::{Value, json};

fn gate() -> GroundFirst {
    GroundFirst::new(
        Some("rules.read".into()),
        vec!["mail.list".into(), "mail.ack".into()],
    )
}

fn read(g: &GroundFirst, agent: &str, workspace: Option<&str>) {
    assert!(g.answered(g.started(agent, workspace)));
}

fn refusal(g: &GroundFirst, agent: &str, workspace: Option<&str>) -> String {
    g.check(agent, "trees.get", workspace)
        .unwrap_err()
        .to_string()
}

#[test]
fn an_agent_that_starts_is_held_until_the_first_tool_has_answered() {
    let g = gate();
    for tool in ["trees.get", "rules.readall", "Rules.Read", ""] {
        assert!(g.check("a", tool, Some("w1")).is_err(), "{tool}");
        assert!(g.check("a", tool, None).is_err(), "{tool}");
    }
    for tool in ["rules.read", "rules_read", "mail.list", "mail_ack"] {
        assert!(g.check("a", tool, Some("w1")).is_ok(), "{tool}");
    }
    let call = g.started("a", Some("w1"));
    assert!(g.check("a", "trees.get", Some("w1")).is_err());
    assert!(g.answered(call));
    assert!(g.check("a", "trees.get", Some("w1")).is_ok());
}

#[test]
fn the_refusal_says_what_to_do() {
    let g = gate();
    assert_eq!(
        refusal(&g, "a", Some("w1")),
        "Refused: you have not called `rules.read` for the workspace w1 yet. Call `rules.read` for the workspace w1, read all of its answer, then make this call again. Name the workspace the same way in both calls."
    );
    assert_eq!(
        refusal(&g, "a", None),
        "Refused: you have not called `rules.read` yet. Call `rules.read`, read all of its answer, then make this call again."
    );
    read(&g, "a", Some("w1"));
    g.compacted("a");
    assert_eq!(
        refusal(&g, "a", Some("w1")),
        "Refused: your context was compacted, so what `rules.read` answered for the workspace w1 is gone from it. Call `rules.read` for the workspace w1, read all of its answer, then make this call again. Name the workspace the same way in both calls."
    );
}

#[test]
fn one_agents_reading_does_not_count_for_another() {
    let g = gate();
    read(&g, "a", Some("w1"));
    assert!(g.check("b", "trees.get", Some("w1")).is_err());
    read(&g, "b", Some("w1"));
    g.compacted("a");
    assert!(g.check("a", "trees.get", Some("w1")).is_err());
    assert!(g.check("b", "trees.get", Some("w1")).is_ok());
}

#[test]
fn each_workspace_is_read_for_itself() {
    let g = gate();
    read(&g, "a", Some("w1"));
    assert!(g.check("a", "trees.get", Some("w2")).is_err());
    assert!(g.check("a", "trees.get", None).is_ok());
    read(&g, "a", Some("w2"));
    assert!(g.check("a", "trees.get", Some("w1")).is_ok());
    assert!(g.check("a", "trees.get", Some("w2")).is_ok());
}

#[test]
fn a_reading_that_named_no_workspace_opens_none() {
    let g = gate();
    read(&g, "a", None);
    assert!(g.check("a", "trees.get", None).is_ok());
    assert!(g.check("a", "trees.get", Some("w1")).is_err());
}

#[test]
fn after_a_compaction_every_workspace_is_read_again() {
    let g = gate();
    read(&g, "a", Some("w1"));
    read(&g, "a", Some("w2"));
    g.compacted("a");
    for workspace in [Some("w1"), Some("w2"), None] {
        assert!(refusal(&g, "a", workspace).contains("was compacted"));
    }
    assert!(!refusal(&g, "a", Some("w3")).contains("was compacted"));
    assert!(g.check("a", "mail.list", Some("w1")).is_ok());
    read(&g, "a", Some("w1"));
    assert!(g.check("a", "trees.get", Some("w1")).is_ok());
    assert!(refusal(&g, "a", Some("w2")).contains("was compacted"));
    // A second compaction before the first is made good.
    g.compacted("a");
    assert!(g.check("a", "trees.get", Some("w1")).is_err());
    assert!(g.check("a", "trees.get", Some("w2")).is_err());
}

#[test]
fn an_agent_that_goes_on_after_it_finished_reads_again() {
    let g = gate();
    read(&g, "a", Some("w1"));
    read(&g, "b", Some("w1"));
    g.finished("a");
    assert_eq!(
        refusal(&g, "a", Some("w1")),
        "Refused: you had finished, so what `rules.read` answered for the workspace w1 before that does not count any more. Call `rules.read` for the workspace w1, read all of its answer, then make this call again. Name the workspace the same way in both calls."
    );
    assert!(refusal(&g, "a", Some("w2")).contains("not called"));
    assert!(g.check("a", "mail.list", Some("w1")).is_ok());
    assert!(g.check("b", "trees.get", Some("w1")).is_ok());
    read(&g, "a", Some("w1"));
    assert!(g.check("a", "trees.get", Some("w1")).is_ok());
}

#[test]
fn an_answer_a_compaction_overtook_does_not_count() {
    let g = gate();
    let early = g.started("a", Some("w1"));
    g.compacted("a");
    let late = g.started("a", Some("w1"));
    assert!(!g.answered(early));
    assert!(g.check("a", "trees.get", Some("w1")).is_err());
    assert!(g.answered(late));
    assert!(g.check("a", "trees.get", Some("w1")).is_ok());
}

#[test]
fn a_call_that_was_never_answered_opens_nothing() {
    let g = gate();
    drop(g.started("a", Some("w1")));
    assert!(g.check("a", "trees.get", Some("w1")).is_err());
}

#[test]
fn the_first_tool_is_asked_for_its_whole_answer() {
    assert_eq!(
        GroundFirst::arguments(&json!({
            "workspace": "w1", "instance": "i1", "known_version": 7, "brief": true
        })),
        json!({"workspace": "w1", "instance": "i1"})
    );
    assert_eq!(GroundFirst::arguments(&Value::Null), json!({}));
}

/// What `agent` is given in `w1` for `answer`, and the call it belongs to.
fn given(g: &GroundFirst, agent: &str, answer: &Value) -> (Value, Started) {
    given_in("w1", g, agent, answer)
}

fn given_in(workspace: &str, g: &GroundFirst, agent: &str, answer: &Value) -> (Value, Started) {
    let text = json!({"type": "text", "text": answer.to_string()});
    let mut given = json!({"content": [text], "structuredContent": answer});
    let mut call = g.started(agent, Some(workspace));
    g.once(&mut call, &mut given, false);
    let text = given["content"][0]["text"].as_str().unwrap();
    let told: Value = serde_json::from_str(text).unwrap();
    assert_eq!(told, given["structuredContent"]);
    (told, call)
}

#[test]
fn a_text_counts_as_given_once_its_answer_has_reached_the_agent() {
    let g = gate();
    let answer = json!({"a": "x".repeat(2000), "b": {"list": vec!["y"; 500]}, "c": "short"});
    // An answer that never arrived, and one a compaction overtook.
    drop(given(&g, "a", &answer));
    let (_, overtaken) = given(&g, "a", &answer);
    g.compacted("a");
    assert!(!g.answered(overtaken));

    let (told, call) = given(&g, "a", &answer);
    assert_eq!(told, answer);
    assert!(g.answered(call));
    let (told, _) = given_in("w2", &g, "a", &answer);
    for text in [&told["a"], &told["b"]["list"]] {
        assert!(text.as_str().unwrap().starts_with("Unchanged"), "{told}");
    }
    assert_eq!(told["c"], "short");
    assert_eq!(given(&g, "b", &answer).0, answer);

    // One word of it changed, or it stands for something else.
    let changed = json!({"a": format!("{}z", "x".repeat(2000)), "d": "x".repeat(2000)});
    assert_eq!(given_in("w2", &g, "a", &changed).0, changed);

    // A call that began before a compaction gets it whole, though it was read.
    let mut early = g.started("a", Some("w1"));
    g.compacted("a");
    let mut late = json!({"structuredContent": answer});
    g.once(&mut early, &mut late, false);
    assert_eq!(late["structuredContent"], answer);
}

#[test]
fn a_text_that_changed_and_changed_back_is_given_again() {
    let first = json!({"rules": "x".repeat(2000)});
    let long = json!({"rules": "y".repeat(2000)});
    for between in [&long, &json!({"rules": "short"}), &json!({})] {
        let g = gate();
        for (workspace, answer) in [("w1", &first), ("w1", between), ("w2", &first)] {
            assert_eq!(&grounds(&g, workspace, answer), answer);
        }
        let told = grounds(&g, "w3", &first);
        assert!(told["rules"].as_str().unwrap().contains("`w2`"), "{told}");
    }
}

#[test]
fn a_text_the_agent_was_since_sent_elsewhere_for_is_given_again() {
    let g = gate();
    let first = json!({"rules": "x".repeat(2000)});
    let second = json!({"rules": "y".repeat(2000)});
    for (workspace, answer) in [("w1", &first), ("w2", &second)] {
        let (told, call) = given_in(workspace, &g, "a", answer);
        assert_eq!(&told, answer);
        assert!(g.answered(call));
    }
    let (told, call) = given(&g, "a", &second);
    assert!(told["rules"].as_str().unwrap().contains("`w2`"), "{told}");
    assert!(g.answered(call));
    assert_eq!(given(&g, "a", &first).0, first);
}

/// The gate, and the seconds by its clock, which stands still until a test
/// moves it.
fn clocked() -> (GroundFirst, Arc<AtomicI64>) {
    let seconds = Arc::new(AtomicI64::new(1_000_000));
    let clock = seconds.clone();
    let g = gate().by_clock(move || clock.load(Ordering::SeqCst));
    (g, seconds)
}

/// The agent `a` calls the first tool in `workspace`; what it is given.
fn grounds(g: &GroundFirst, workspace: &str, answer: &Value) -> Value {
    let (told, call) = given_in(workspace, g, "a", answer);
    assert!(g.answered(call));
    told
}

#[test]
fn whoever_calls_it_again_in_a_workspace_is_given_every_text_whole() {
    let (g, seconds) = clocked();
    let answer = json!({"rules": "x".repeat(2000), "list": vec!["y"; 500]});
    let changed = json!({"rules": "z".repeat(2000), "list": vec!["y"; 500]});
    for (later, answer) in [(0, &answer), (0, &answer), (60, &changed), (3600, &changed)] {
        seconds.fetch_add(later, Ordering::SeqCst);
        assert_eq!(&grounds(&g, "w1", answer), answer);
    }
}

#[test]
fn each_round_through_the_workspaces_gives_a_text_once() {
    let (g, seconds) = clocked();
    let answer = json!({"rules": "x".repeat(2000)});
    // A round an hour later, one at once, and each begun somewhere else.
    let rounds = [
        (0, ["w1", "w2", "w3", "w4"]),
        (3600, ["w3", "w1", "w4", "w2"]),
        (0, ["w2", "w4", "w1", "w3"]),
    ];
    for (later, round) in rounds {
        seconds.fetch_add(later, Ordering::SeqCst);
        assert_eq!(grounds(&g, round[0], &answer), answer, "{round:?}");
        for workspace in &round[1..] {
            seconds.fetch_add(60, Ordering::SeqCst);
            let told = grounds(&g, workspace, &answer);
            let instead = told["rules"].as_str().unwrap();
            assert!(instead.starts_with("Unchanged"), "{round:?}: {told}");
            assert!(instead.contains(&format!("`{}`", round[0])), "{told}");
        }
    }
}

#[test]
fn a_text_counts_as_just_given_for_ten_minutes() {
    let (g, seconds) = clocked();
    let answer = json!({"rules": "x".repeat(2000)});
    // The last one: a clock that was set back says nothing about how long ago.
    let steps = [
        ("w1", 0, true),
        ("w2", 600, false),
        ("w3", 1, true),
        ("w4", 600, false),
        ("w5", -1300, true),
    ];
    for (workspace, later, whole) in steps {
        seconds.fetch_add(later, Ordering::SeqCst);
        let told = grounds(&g, workspace, &answer);
        assert_eq!(told == answer, whole, "{workspace}: {told}");
    }
}

#[test]
fn a_fixed_list_is_given_once_and_what_steers_an_agent_each_time() {
    let (g, seconds) = clocked();
    let list = |of: &str| json!(vec![of; 500]);
    let answer = json!({
        "resources": list("kind"),
        "you": {"workspaces": list("place"), "rules": "x".repeat(2000)},
        "governance": {"act_modes": list("act")},
        "seat": {"working_set": {"items": list("item")}, "brief": "y".repeat(2000)},
    });
    assert_eq!(grounds(&g, "w1", &answer), answer);
    for workspace in ["w1", "w1", "w2", "w1"] {
        seconds.fetch_add(3600, Ordering::SeqCst);
        let told = grounds(&g, workspace, &answer);
        for fixed in ["/resources", "/you/workspaces", "/governance/act_modes"] {
            let instead = told.pointer(fixed).unwrap().as_str().unwrap();
            assert!(instead.starts_with("Unchanged"), "{fixed}: {instead}");
            assert!(instead.contains("`w1`"), "{fixed}: {instead}");
            assert!(!instead.contains(" ago"), "{fixed}: {instead}");
        }
        for steers in ["/you/rules", "/seat/working_set/items", "/seat/brief"] {
            assert_eq!(told.pointer(steers), answer.pointer(steers), "{steers}");
        }
    }
    // One that changed comes whole, and after a compaction all of them do.
    let mut changed = answer.clone();
    changed["resources"] = list("another kind");
    let told = grounds(&g, "w1", &changed);
    assert_eq!(told["resources"], changed["resources"]);
    g.compacted("a");
    assert_eq!(grounds(&g, "w1", &changed), changed);
}

#[test]
fn an_answer_left_half_read_is_not_taken_up_again_much_later() {
    let (g, seconds) = clocked();
    let g = g.in_parts(4000);
    let answer = json!({"content": [{"type": "text", "text": "Rules. ".repeat(2000)}]});
    let part = g.first_part(g.started("a", Some("w1")), &answer).unwrap();
    let again = || g.step("a", Some("w1"), &json!({})).unwrap();
    seconds.fetch_add(600, Ordering::SeqCst);
    assert_eq!(again(), Some(part));
    // None: the server is asked again.
    seconds.fetch_add(1, Ordering::SeqCst);
    assert_eq!(again(), None);
}

#[test]
fn an_answer_that_is_no_json_is_given_as_it_is() {
    let g = gate();
    let text = "Rules. ".repeat(300);
    let answer = json!({"content": [{"type": "text", "text": text}]});
    for _ in 0..2 {
        let mut call = g.started("a", None);
        let mut given = answer.clone();
        g.once(&mut call, &mut given, false);
        assert_eq!(given, answer);
        assert!(g.answered(call));
    }
}

#[test]
fn without_a_first_tool_nothing_is_held() {
    let g = GroundFirst::new(None, Vec::new());
    assert!(!g.is_first("rules.read"));
    g.compacted("a");
    assert!(g.check("a", "trees.get", Some("w1")).is_ok());
    assert!(g.check("a", "lanes.land", None).is_ok());
}
