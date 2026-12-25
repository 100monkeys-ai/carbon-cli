//! zaru ITEM-1787: runs of one token share its MCP session and the tool list
//! that session was shown, so that a call is one request. Each run is the
//! real binary; each server here listens on 127.0.0.1.

mod common;

use std::path::Path;
use std::process::{Command, Output};
use std::sync::{Arc, Mutex};

use common::{CARBON_TOOLS, Mock, Reply, SESSION, TOKEN, handler};
use serde_json::{Value, json};

const OTHER_TOKEN: &str = "tok_OTHER_value_456";
/// What a run sends when nothing is kept: the mock lists its tools in two pages.
const WHOLE: [&str; 5] = [
    "initialize",
    "notifications/initialized",
    "tools/list",
    "tools/list",
    "tools/call",
];
const LISTS_AGAIN: [&str; 3] = ["tools/list", "tools/list", "tools/call"];

/// Run the binary with its cache in `cache` and a clean environment.
async fn carbon(mock: &Mock, cache: &Path, args: &[&str], env: &[(&str, &str)]) -> Output {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_carbon"));
    cmd.args(args);
    for k in [
        "CARBON_WORKSPACE",
        "CARBON_TREE",
        "CARBON_INSTANCE",
        "CARBON_PROFILE",
        "CARBON_SESSION",
        "CARBON_HARNESS",
        "CARBON_MODEL",
    ] {
        cmd.env_remove(k);
    }
    cmd.env("CARBON_SERVER", &mock.url)
        .env("CARBON_TOKEN", TOKEN)
        .env("CARBON_KEYRING", "off")
        .env("CARBON_CONFIG", cache.join("no-config.toml"))
        .env("CARBON_CACHE_DIR", cache)
        .env("CARBON_SITE_URL", "http://127.0.0.1:9");
    for (k, v) in env {
        cmd.env(k, v);
    }
    tokio::task::spawn_blocking(move || cmd.output().unwrap())
        .await
        .unwrap()
}

fn assert_ok(o: &Output) {
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
}

/// The methods of the requests from the `from`th on.
fn methods(mock: &Mock, from: usize) -> Vec<String> {
    mock.requests()[from..]
        .iter()
        .map(|r| r.method.clone())
        .collect()
}

/// An object schema declaring these properties.
fn declares(props: &[&str]) -> Value {
    let props: serde_json::Map<String, Value> = props
        .iter()
        .map(|p| (p.to_string(), json!({"type": "string"})))
        .collect();
    json!({"type": "object", "additionalProperties": false, "properties": props})
}

fn echoed() -> common::Handler {
    handler(|name, args| Reply::Json(json!({"tool": name, "arguments": args})))
}

async fn server() -> Mock {
    Mock::builder()
        .tools(CARBON_TOOLS)
        .schema("trees.get", declares(&["path_or_id", "workspace"]))
        .accept(&[OTHER_TOKEN])
        .start(|_, _| echoed())
        .await
}

const CALL: [&str; 5] = ["-w", "w-1", "call", "trees.get", r#"{"path_or_id":"x"}"#];

#[tokio::test]
async fn the_next_call_of_a_token_is_one_request() {
    let mock = server().await;
    let cache = tempfile::tempdir().unwrap();
    assert_ok(&carbon(&mock, cache.path(), &CALL, &[]).await);
    assert_eq!(methods(&mock, 0), WHOLE);

    let before = mock.requests().len();
    assert_ok(&carbon(&mock, cache.path(), &CALL, &[]).await);
    assert_eq!(methods(&mock, before), ["tools/call"]);
    let call = &mock.requests()[before];
    assert_eq!(call.headers["mcp-session-id"], SESSION);
    assert_eq!(call.headers["mcp-protocol-version"], "2025-06-18");
    // The kept list still says that the tool takes a workspace.
    assert_eq!(
        call.body["params"]["arguments"],
        json!({"path_or_id": "x", "workspace": "w-1"})
    );

    // A typed command goes by the same list.
    let before = mock.requests().len();
    let typed = ["-w", "w-1", "lane", "get", "x"];
    assert_ok(&carbon(&mock, cache.path(), &typed, &[]).await);
    assert_eq!(methods(&mock, before), ["tools/call"]);
}

#[tokio::test]
async fn another_token_or_profile_opens_its_own_session() {
    let mock = server().await;
    let cache = tempfile::tempdir().unwrap();
    assert_ok(&carbon(&mock, cache.path(), &CALL, &[]).await);

    let before = mock.requests().len();
    let other = [("CARBON_TOKEN", OTHER_TOKEN)];
    assert_ok(&carbon(&mock, cache.path(), &CALL, &other).await);
    assert_eq!(methods(&mock, before), WHOLE);
    assert!(
        !mock.requests()[before]
            .headers
            .contains_key("mcp-session-id")
    );

    // The same token under another profile, too.
    let config = cache.path().join("config.toml");
    std::fs::write(&config, "[profiles.worker-5]\nworkspace = \"w-1\"\n").unwrap();
    let before = mock.requests().len();
    let env = [
        ("CARBON_CONFIG", config.to_str().unwrap()),
        ("CARBON_PROFILE", "worker-5"),
    ];
    assert_ok(&carbon(&mock, cache.path(), &CALL, &env).await);
    assert_eq!(methods(&mock, before), WHOLE);
}

#[tokio::test]
async fn a_session_the_server_no_longer_has_is_opened_again_and_the_call_runs_once() {
    let ran = Arc::new(Mutex::new(0));
    let count = ran.clone();
    let mock = Mock::builder()
        .tools(CARBON_TOOLS)
        .start(move |_, _| {
            handler(move |_, _| {
                *count.lock().unwrap() += 1;
                Reply::Json(json!({}))
            })
        })
        .await;
    let cache = tempfile::tempdir().unwrap();
    // A write without an idempotency key: the server refused it unread.
    let write = ["call", "lanes.create", r#"{"workspace":"w-1","label":"x"}"#];
    assert_ok(&carbon(&mock, cache.path(), &write, &[]).await);
    mock.changes.end_session(SESSION);

    let before = mock.requests().len();
    assert_ok(&carbon(&mock, cache.path(), &write, &[]).await);
    assert_eq!(
        methods(&mock, before),
        [
            "tools/call",
            "initialize",
            "notifications/initialized",
            "tools/call"
        ]
    );
    assert_eq!(*ran.lock().unwrap(), 2);

    // The new session was shown no list yet, so the next run asks for it:
    // the server can tell a session of a change only against what it showed.
    let before = mock.requests().len();
    assert_ok(&carbon(&mock, cache.path(), &write, &[]).await);
    assert_eq!(methods(&mock, before), LISTS_AGAIN);
}

#[tokio::test]
async fn a_server_that_took_up_another_protocol_revision_gets_a_new_session() {
    let mock = server().await;
    let cache = tempfile::tempdir().unwrap();
    assert_ok(&carbon(&mock, cache.path(), &CALL, &[]).await);
    *mock.changes.protocol.lock().unwrap() = Some("2026-11-25".to_string());
    assert_ok(&carbon(&mock, cache.path(), &CALL, &[]).await);
    let before = mock.requests().len();
    assert_ok(&carbon(&mock, cache.path(), &CALL, &[]).await);
    assert_eq!(methods(&mock, before), LISTS_AGAIN);
    let last = mock.requests().pop().unwrap();
    assert_eq!(last.headers["mcp-protocol-version"], "2026-11-25");
}

#[tokio::test]
async fn a_changed_schema_the_server_announces_is_listed_again() {
    let changed = Arc::new(Mutex::new(false));
    let now = changed.clone();
    let mock = Mock::builder()
        .tools(CARBON_TOOLS)
        .start(move |_, _| {
            handler(move |name, _| {
                if *now.lock().unwrap() {
                    // Carbon Forge ADR-0241 D4.
                    let rider = json!({"schema_changed": {"tool": name, "hash": "ab"}});
                    Reply::Rider(json!({}), rider)
                } else {
                    Reply::Json(json!({}))
                }
            })
        })
        .await;
    let cache = tempfile::tempdir().unwrap();
    assert_ok(&carbon(&mock, cache.path(), &CALL, &[]).await);
    *changed.lock().unwrap() = true;
    let before = mock.requests().len();
    assert_ok(&carbon(&mock, cache.path(), &CALL, &[]).await);
    assert_eq!(methods(&mock, before), ["tools/call"]);

    let before = mock.requests().len();
    assert_ok(&carbon(&mock, cache.path(), &CALL, &[]).await);
    assert_eq!(methods(&mock, before), LISTS_AGAIN);
}

#[tokio::test]
async fn arguments_refused_under_a_kept_list_are_composed_again_by_the_new_one() {
    // The tool takes no workspace at first, then requires one.
    let requires = Arc::new(Mutex::new(false));
    let now = requires.clone();
    let mock = Mock::builder()
        .tools(CARBON_TOOLS)
        .schema("trees.get", declares(&["path_or_id"]))
        .start(move |_, _| {
            handler(move |_, args| {
                if *now.lock().unwrap() && args.get("workspace").is_none() {
                    return Reply::Rpc(
                        -32602,
                        "Invalid tool arguments. `trees.get` requires `workspace`.".into(),
                        json!({}),
                    );
                }
                Reply::Json(json!({"arguments": args}))
            })
        })
        .await;
    let cache = tempfile::tempdir().unwrap();
    assert_ok(&carbon(&mock, cache.path(), &CALL, &[]).await);
    *requires.lock().unwrap() = true;
    mock.changes
        .set_schema("trees.get", declares(&["path_or_id", "workspace"]));

    let before = mock.requests().len();
    let o = carbon(&mock, cache.path(), &CALL, &[]).await;
    assert_ok(&o);
    assert_eq!(
        methods(&mock, before),
        ["tools/call", "tools/list", "tools/list", "tools/call"]
    );
    let v: Value = serde_json::from_slice(&o.stdout).unwrap();
    assert_eq!(v["arguments"]["workspace"], "w-1");

    // With no workspace to add, the call is refused before it is sent.
    let before = mock.tool_calls().len();
    let bare = ["call", "trees.get", r#"{"path_or_id":"x"}"#];
    let o = carbon(&mock, cache.path(), &bare, &[]).await;
    assert_eq!(o.status.code(), Some(1));
    assert_eq!(mock.tool_calls().len(), before);
}

#[tokio::test]
async fn a_tool_missing_from_a_kept_list_is_looked_for_on_the_server() {
    let mock = server().await;
    let cache = tempfile::tempdir().unwrap();
    assert_ok(&carbon(&mock, cache.path(), &CALL, &[]).await);
    mock.changes.add_tool("trees.blame");
    let before = mock.requests().len();
    let new = ["call", "trees.blame", r#"{"workspace":"w-1"}"#];
    assert_ok(&carbon(&mock, cache.path(), &new, &[]).await);
    assert_eq!(methods(&mock, before), LISTS_AGAIN);
}

#[tokio::test]
async fn carbon_tools_shows_what_the_server_lists_now() {
    let mock = server().await;
    let cache = tempfile::tempdir().unwrap();
    assert_ok(&carbon(&mock, cache.path(), &CALL, &[]).await);
    mock.changes.add_tool("trees.blame");
    let o = carbon(&mock, cache.path(), &["tools"], &[]).await;
    assert_ok(&o);
    assert!(String::from_utf8_lossy(&o.stdout).contains("trees.blame"));
}

#[tokio::test]
async fn a_cache_that_cannot_be_written_costs_only_the_requests_it_saves() {
    let mock = server().await;
    let tmp = tempfile::tempdir().unwrap();
    let file = tmp.path().join("not-a-directory");
    std::fs::write(&file, b"").unwrap();
    let env = [("CARBON_CACHE_DIR", file.to_str().unwrap())];
    for _ in 0..2 {
        let before = mock.requests().len();
        assert_ok(&carbon(&mock, tmp.path(), &CALL, &env).await);
        assert_eq!(methods(&mock, before), WHOLE);
    }
}

/// A grant-backed profile's held token, revoked while its session is kept: the
/// call is refused, exchanged for once and sent again (R13.17).
#[tokio::test]
async fn a_revoked_held_token_is_exchanged_for_once_from_a_kept_session() {
    const GRANT: &str = "6f1c2a3b-0000-4000-8000-0000000000a1";
    let revoked = Arc::new(Mutex::new(Vec::new()));
    let minted = Arc::new(Mutex::new(0));
    let count = minted.clone();
    let mut tools = CARBON_TOOLS.to_vec();
    tools.push("tokens.exchange");
    let mock = Mock::builder()
        .tools(&tools)
        .accept(&["minted-1", "minted-2"])
        .revoked(revoked.clone())
        .start(move |_, _| {
            handler(move |name, args| {
                if name != "tokens.exchange" {
                    return Reply::Json(json!({"tool": name, "arguments": args}));
                }
                let mut n = count.lock().unwrap();
                *n += 1;
                Reply::Json(json!({
                    "access_token": format!("minted-{n}"),
                    "expires_in": 3600,
                    "grant": {"id": GRANT, "seat": "worker-5"},
                    "session": {"id": "6f1c2a3b-0000-4000-8000-0000000000d4"}
                }))
            })
        })
        .await;
    let tmp = tempfile::tempdir().unwrap();
    let config = tmp.path().join("config.toml");
    std::fs::write(
        &config,
        format!(
            "[profiles.worker-5]\nserver = \"{}\"\nworkspace = \"w-5\"\ngrant = \"{GRANT}\"\n",
            mock.url
        ),
    )
    .unwrap();
    let tokens = tmp.path().join("tokens");
    let env = [
        ("CARBON_CONFIG", config.to_str().unwrap()),
        ("CARBON_KEYRING", "file"),
        ("CARBON_TOKEN_DIR", tokens.to_str().unwrap()),
        ("CARBON_SYSTEMD_CREDS", "off"),
    ];
    let args = ["--profile", "worker-5", "lane", "get", "x"];
    assert_ok(&carbon(&mock, tmp.path(), &args, &env).await);
    let before = mock.requests().len();
    assert_ok(&carbon(&mock, tmp.path(), &args, &env).await);
    assert_eq!(methods(&mock, before), ["tools/call"]);

    revoked.lock().unwrap().push("minted-1".to_string());
    assert_ok(&carbon(&mock, tmp.path(), &args, &env).await);
    assert_eq!(*minted.lock().unwrap(), 2);
    let last = mock.requests().pop().unwrap();
    assert_eq!(last.method, "tools/call");
    assert_eq!(last.headers["authorization"], "Bearer minted-2");
}
