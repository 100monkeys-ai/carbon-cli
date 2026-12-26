//! What an agent must do first (Carbon Forge ADR-0249 D3): until the first
//! tool has answered, at the start and after every compaction, the agent's
//! other calls are held.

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
    let (told, _) = given(&g, "a", &answer);
    for text in [&told["a"], &told["b"]["list"]] {
        assert!(text.as_str().unwrap().starts_with("Unchanged"), "{told}");
    }
    assert_eq!(told["c"], "short");
    assert_eq!(given(&g, "b", &answer).0, answer);

    // One word of it changed, or it stands for something else.
    let changed = json!({"a": format!("{}z", "x".repeat(2000)), "d": "x".repeat(2000)});
    assert_eq!(given(&g, "a", &changed).0, changed);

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
        for answer in [&first, between, &first] {
            let (told, call) = given(&g, "a", answer);
            assert_eq!(&told, answer);
            assert!(g.answered(call));
        }
        let (told, _) = given(&g, "a", &first);
        assert!(told["rules"].as_str().unwrap().contains("`w1`"), "{told}");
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
