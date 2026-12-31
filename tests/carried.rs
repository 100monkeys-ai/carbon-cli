//! The code that may come with the first tool's answer: kept for each agent
//! and workspace, sent beside its calls, and gone after a compaction.

use carbon_cli::carried::Carried;
use carbon_cli::ground_first::GroundFirst;
use serde_json::{Value, json};

fn gate() -> GroundFirst {
    GroundFirst::new(Some("rules.read".into()), Vec::new())
}

/// `agent` reads what comes first in `workspace`, and `code` comes with it.
fn read(g: &GroundFirst, agent: &str, workspace: &str, code: Option<&str>) {
    let mut answer = json!({"content": [], "_meta": {"grounding_code": code, "other": 1}});
    let mut call = g.started(agent, Some(workspace));
    call.take_code(&mut answer);
    assert_eq!(answer, json!({"content": [], "_meta": {"other": 1}}));
    assert!(g.answered(call));
}

/// The code that goes beside a call of `agent` with `arguments`.
fn code(g: &GroundFirst, agent: &str, arguments: Value) -> Option<String> {
    code_of(&g.carried(agent), arguments)
}

fn code_of(carried: &Carried, arguments: Value) -> Option<String> {
    let beside = carried.beside(&json!({"name": "trees.get", "arguments": arguments}));
    let code = beside
        .into_iter()
        .find(|(name, _)| *name == "grounding_code");
    code.and_then(|(_, code)| code.as_str().map(str::to_owned))
}

#[test]
fn each_agent_carries_the_code_of_each_workspace_apart() {
    let g = gate();
    read(&g, "a", "w1", Some("A1"));
    read(&g, "a", "w2", Some("A2"));
    read(&g, "b", "w1", Some("B1"));
    let in_one = |agent| code(&g, agent, json!({"workspace": "w1"}));
    assert_eq!(in_one("a").as_deref(), Some("A1"));
    assert_eq!(in_one("b").as_deref(), Some("B1"));
    assert_eq!(in_one("c"), None);
    let second = code(&g, "a", json!({"workspace": " w2 "}));
    assert_eq!(second.as_deref(), Some("A2"));
    assert_eq!(code(&g, "a", json!({"workspace": "w3"})), None);
    // A call that names no workspace carries any of the agent's.
    let any = code(&g, "a", json!({})).unwrap();
    assert!(["A1", "A2"].contains(&any.as_str()), "{any}");
}

#[test]
fn a_code_goes_with_the_text_it_came_with() {
    let g = gate();
    read(&g, "a", "w1", Some("A1"));
    read(&g, "b", "w1", Some("B1"));
    // What a client was handed before forgets too.
    let before = g.carried("a");
    let late = g.started("a", Some("w1"));
    g.compacted("a");
    let named = || json!({"workspace": "w1"});
    assert_eq!(code_of(&before, named()), None);
    assert_eq!(code(&g, "a", named()), None);
    assert_eq!(code(&g, "a", json!({})), None);
    assert_eq!(code(&g, "b", named()).as_deref(), Some("B1"));

    let mut answer = json!({"_meta": {"grounding_code": "A2"}});
    let mut late = late;
    late.take_code(&mut answer);
    assert_eq!(answer, json!({}));
    assert!(!g.answered(late));
    assert_eq!(code(&g, "a", named()), None);

    read(&g, "a", "w1", Some("A3"));
    assert_eq!(code(&g, "a", named()).as_deref(), Some("A3"));
    // The server asks for none any more.
    read(&g, "a", "w1", None);
    assert_eq!(code(&g, "a", named()), None);
}

#[test]
fn only_the_first_tool_is_told_that_the_code_is_carried() {
    let g = gate();
    let names = |tool: &str| {
        let beside = g
            .carried("a")
            .beside(&json!({"name": tool, "arguments": {}}));
        beside.into_iter().map(|(name, _)| name).collect::<Vec<_>>()
    };
    assert_eq!(names("rules.read"), ["carries_grounding_code"]);
    assert_eq!(names("rules_read"), ["carries_grounding_code"]);
    assert!(names("trees.get").is_empty());
}
