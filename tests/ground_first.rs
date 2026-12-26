//! What an agent must do first (Carbon Forge ADR-0249 D3): until the first
//! tool has answered, at the start and after every compaction, the agent's
//! other calls are held.

use carbon_cli::ground_first::GroundFirst;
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

#[test]
fn without_a_first_tool_nothing_is_held() {
    let g = GroundFirst::new(None, Vec::new());
    assert!(!g.is_first("rules.read"));
    g.compacted("a");
    assert!(g.check("a", "trees.get", Some("w1")).is_ok());
    assert!(g.check("a", "lanes.land", None).is_ok());
}
