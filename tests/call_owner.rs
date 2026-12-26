//! Which agent of a harness made a tool call (Carbon Forge ADR-0249 D2): the
//! name comes from the harness's hook alone, and a call whose owner is not
//! certain is refused.

use std::sync::Arc;
use std::time::Duration;

use carbon_cli::call_owner::{Agent, CallOwners, Refusal};
use serde_json::{Value, json};

const SHORT: Duration = Duration::from_millis(50);
const LONG: Duration = Duration::from_secs(20);

fn owners() -> CallOwners {
    CallOwners::new(SHORT)
}

fn main_agent() -> Agent {
    Agent {
        session: "s1".into(),
        id: None,
        kind: None,
    }
}

fn helper(id: &str) -> Agent {
    Agent {
        session: "s1".into(),
        id: Some(id.into()),
        kind: Some("reader".into()),
    }
}

/// What the hook sends: the harness fills an absent field in as empty text,
/// and a call's input as JSON text.
fn said(call: &str, agent: &str, input: &Value) -> Value {
    let kind = if agent.is_empty() { "" } else { "reader" };
    json!({"id": call, "session": "s1", "agent": agent, "kind": kind, "input": input.to_string()})
}

#[tokio::test]
async fn a_call_belongs_to_the_agent_the_hook_named() {
    let o = owners();
    let input = json!({"q": "x"});
    o.name(&said("c1", "", &input), None).unwrap();
    o.name(&said("c2", "h1", &input), None).unwrap();
    assert_eq!(o.owner(Some("c2"), &input).await, Ok(helper("h1")));
    assert_eq!(o.owner(Some("c1"), &input).await, Ok(main_agent()));
}

#[tokio::test]
async fn a_name_an_agent_writes_into_its_call_is_not_read() {
    let o = owners();
    let input = json!({"agent": "h2", "id": "c9", "session": "s9", "_meta": {"agent": "h2"}});
    o.name(&said("c1", "h1", &input), None).unwrap();
    assert_eq!(o.owner(Some("c1"), &input).await, Ok(helper("h1")));
}

#[tokio::test]
async fn an_agent_cannot_name_an_owner() {
    let o = owners();
    let input = json!({});
    assert_eq!(
        o.name(&said("c1", "h2", &input), Some("c0")),
        Err(Refusal::NotTheHook)
    );
    assert_eq!(
        o.name(&said("c1", "h2", &input), Some("")),
        Err(Refusal::NotTheHook)
    );
    assert_eq!(o.owner(Some("c1"), &input).await, Err(Refusal::NotNamed));
}

#[tokio::test]
async fn a_call_without_an_id_is_refused_and_says_what_is_missing() {
    let o = owners();
    let input = json!({});
    assert_eq!(o.owner(None, &input).await, Err(Refusal::NoId));
    assert_eq!(o.owner(Some(""), &input).await, Err(Refusal::NoId));
    o.name(&said("c1", "", &input), None).unwrap();
    assert_eq!(o.owner(None, &input).await, Err(Refusal::IdNoLongerSent));
}

#[tokio::test]
async fn a_call_nobody_named_is_refused_and_a_late_name_does_not_revive_it() {
    let o = owners();
    let input = json!({});
    assert_eq!(o.owner(Some("c1"), &input).await, Err(Refusal::NotNamed));
    assert_eq!(
        o.name(&said("c1", "h1", &input), None),
        Err(Refusal::UsedBefore)
    );
    assert_eq!(o.owner(Some("c1"), &input).await, Err(Refusal::UsedBefore));
}

#[test]
fn the_refusal_of_a_call_nobody_named_says_what_to_do() {
    assert_eq!(
        Refusal::NotNamed.to_string(),
        "Refused: no hook said which agent made this call. If this agent started before the plugin was switched on, start a new agent, or use the command line. Otherwise see whether the plugin is switched on."
    );
}

#[tokio::test]
async fn a_call_waits_for_a_name_that_is_on_its_way() {
    let o = Arc::new(CallOwners::new(LONG));
    let input = json!({"q": 1});
    let call = {
        let (o, input) = (o.clone(), input.clone());
        tokio::spawn(async move { o.owner(Some("c1"), &input).await })
    };
    tokio::time::sleep(SHORT).await;
    o.name(&said("c0", "", &input), None).unwrap();
    o.name(&said("c1", "h1", &input), None).unwrap();
    assert_eq!(call.await.unwrap(), Ok(helper("h1")));
}

#[tokio::test]
async fn two_owners_for_one_call_are_refused_whoever_came_first() {
    let input = json!({});
    for (first, second) in [("h1", "h2"), ("h2", "h1"), ("", "h1"), ("h1", "")] {
        let o = owners();
        o.name(&said("c1", first, &input), None).unwrap();
        assert_eq!(
            o.name(&said("c1", second, &input), None),
            Err(Refusal::NamedTwice)
        );
        // The first name again does not mend it.
        assert_eq!(
            o.name(&said("c1", first, &input), None),
            Err(Refusal::NamedTwice)
        );
        assert_eq!(o.owner(Some("c1"), &input).await, Err(Refusal::NamedTwice));
    }
}

#[tokio::test]
async fn a_hook_that_runs_twice_and_says_the_same_does_no_harm() {
    let o = owners();
    let input = json!({"q": "x"});
    o.name(&said("c1", "h1", &input), None).unwrap();
    o.name(&said("c1", "h1", &input), None).unwrap();
    assert_eq!(o.owner(Some("c1"), &input).await, Ok(helper("h1")));
}

#[tokio::test]
async fn an_id_serves_one_call() {
    let o = owners();
    let input = json!({});
    o.name(&said("c1", "h1", &input), None).unwrap();
    assert_eq!(o.owner(Some("c1"), &input).await, Ok(helper("h1")));
    assert_eq!(o.owner(Some("c1"), &input).await, Err(Refusal::UsedBefore));
    assert_eq!(
        o.name(&said("c1", "h2", &input), None),
        Err(Refusal::UsedBefore)
    );
}

#[tokio::test]
async fn a_call_another_plugin_changed_is_refused() {
    let o = owners();
    let input = json!({"path": "a", "n": 1});
    for (call, arrived) in [
        ("c1", json!({"path": "b", "n": 1})),
        ("c2", json!({"path": "a"})),
        ("c3", json!({"path": "a", "n": 1, "more": true})),
        ("c4", json!({})),
        ("c5", Value::Null),
    ] {
        o.name(&said(call, "h1", &input), None).unwrap();
        assert_eq!(
            o.owner(Some(call), &arrived).await,
            Err(Refusal::Changed),
            "{arrived}"
        );
    }
}

#[tokio::test]
async fn the_same_input_in_another_form_is_not_a_change() {
    let o = owners();
    let long = "line \"one\"\n\tzwei: äöü 🦀 ${x}\n".repeat(20_000);
    let input = json!({"b": [1, 2.5, null], "a": long});
    // The keys in another order, and the input as an object instead of text.
    let text = format!(r#"{{"a": {}, "b": [1, 2.5, null]}}"#, json!(long));
    let mut hook = said("c1", "", &input);
    hook["input"] = json!(text);
    o.name(&hook, None).unwrap();
    assert_eq!(o.owner(Some("c1"), &input).await, Ok(main_agent()));
    hook["id"] = json!("c2");
    hook["input"] = input.clone();
    o.name(&hook, None).unwrap();
    assert_eq!(o.owner(Some("c2"), &input).await, Ok(main_agent()));
    // A tool without arguments.
    o.name(&said("c3", "", &json!({})), None).unwrap();
    assert_eq!(o.owner(Some("c3"), &Value::Null).await, Ok(main_agent()));
}

#[tokio::test]
async fn a_hook_that_says_too_little_names_nobody() {
    let whole = said("c1", "h1", &json!({}));
    for (key, value) in [
        ("id", json!("")),
        ("id", json!("${tool_use_id}")),
        ("id", json!(7)),
        ("session", json!("")),
        ("session", json!("${session_id}")),
        ("agent", json!("${agent_id}")),
        ("agent", Value::Null),
        ("kind", json!("${agent_type}")),
        ("kind", Value::Null),
        ("input", Value::String("${tool_input}".into())),
        ("input", json!("not json")),
        ("input", json!("[1]")),
        ("input", json!(3)),
    ] {
        let o = owners();
        let mut hook = whole.clone();
        hook[key] = value;
        assert_eq!(
            o.name(&hook, None),
            Err(Refusal::HookSaidTooLittle),
            "{hook}"
        );
        assert_eq!(
            o.owner(Some("c1"), &json!({})).await,
            Err(Refusal::NotNamed)
        );
    }
    for key in ["id", "session", "agent", "kind", "input"] {
        let mut hook = whole.clone();
        hook.as_object_mut().unwrap().remove(key);
        assert_eq!(
            owners().name(&hook, None),
            Err(Refusal::HookSaidTooLittle),
            "{hook}"
        );
    }
}

#[tokio::test]
async fn a_helper_the_harness_does_not_name_stops_every_call() {
    let input = json!({});
    let o = owners();
    let started = json!({"session": "s1", "agent": "h1", "kind": "reader"});
    o.helper_started(&started, None).unwrap();
    o.name(&said("c1", "", &input), None).unwrap();
    assert_eq!(o.owner(Some("c1"), &input).await, Ok(main_agent()));

    // The harness fills in empty text for a field it no longer has, so this
    // helper's calls would pass for the main agent's.
    for agent in [json!(""), json!("${agent_id}"), Value::Null] {
        let o = owners();
        o.name(&said("c1", "", &input), None).unwrap();
        assert_eq!(
            o.helper_started(&json!({"session": "s1", "agent": agent}), None),
            Err(Refusal::HelperNotNamed)
        );
        assert_eq!(
            o.owner(Some("c1"), &input).await,
            Err(Refusal::HelperNotNamed)
        );
        o.helper_started(&started, None).unwrap();
        o.name(&said("c2", "h1", &input), None).unwrap();
        assert_eq!(
            o.owner(Some("c2"), &input).await,
            Err(Refusal::HelperNotNamed)
        );
    }

    // An agent cannot report a helper.
    let o = owners();
    assert_eq!(
        o.helper_started(&json!({"agent": ""}), Some("c0")),
        Err(Refusal::NotTheHook)
    );
    o.name(&said("c1", "", &input), None).unwrap();
    assert_eq!(o.owner(Some("c1"), &input).await, Ok(main_agent()));
}

#[tokio::test]
async fn calls_at_once_keep_their_owners() {
    let o = Arc::new(CallOwners::new(LONG));
    let calls: Vec<_> = (0..100)
        .map(|n| {
            let o = o.clone();
            tokio::spawn(async move {
                let input = json!({"n": n});
                (n, o.owner(Some(&format!("c{n}")), &input).await)
            })
        })
        .collect();
    for n in (0..100).rev() {
        let (call, agent) = (format!("c{n}"), format!("h{}", n % 7));
        let input = json!({"n": n});
        o.name(&said(&call, &agent, &input), None).unwrap();
        tokio::task::yield_now().await;
    }
    for call in calls {
        let (n, owner) = call.await.unwrap();
        assert_eq!(owner, Ok(helper(&format!("h{}", n % 7))), "c{n}");
    }
}

#[tokio::test]
async fn calls_that_never_come_do_not_pile_up() {
    let o = owners();
    let input = json!({});
    for n in 0..=256 {
        let call = format!("c{n}");
        o.name(&said(&call, "h1", &input), None).unwrap();
    }
    assert_eq!(o.owner(Some("c0"), &input).await, Err(Refusal::NotNamed));
    assert_eq!(o.owner(Some("c1"), &input).await, Ok(helper("h1")));
    assert_eq!(o.owner(Some("c256"), &input).await, Ok(helper("h1")));
}
