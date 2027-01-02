//! `carbon spawn` end to end against the in-process mock server (Carbon Forge
//! ADR-0234 D3, D4.1, D6, as amended 2026-12-19; DEC-234 clauses 3, 4 and 6).
//! A coordinator's grant-backed profile mints a child with `tokens.spawn`,
//! runs a harness command as the child, brokers and renews the child's token
//! while it runs, and ends it with `tokens.end_spawn` when the command exits.
//! No secret, the person's, the session's or the child's, is printed, put in
//! the child's environment or written to a file; the child's CLI profile and
//! MCP config reach only the child's own token, through the broker.
#![cfg(unix)]

mod common;

use std::process::{Command, Output};
use std::sync::{Arc, Mutex};

use common::{CARBON_TOOLS, Mock, Reply, TOKEN, handler};
use serde_json::{Value, json};

const GRANT: &str = "6f1c2a3b-0000-4000-8000-0000000000a1";
/// The session token the mock exchanges under the grant.
const MINTED: &str = "exch_MINTED_value_456";
/// The child's first token, short-lived in the tests that renew it.
const CHILD: &str = "child_SECRET_value_789";
/// The child's token after its renewal.
const RENEWED: &str = "child_RENEWED_value_012";
const CHILD_ID: &str = "6f1c2a3b-0000-4000-8000-0000000000e5";
const RENEWED_ID: &str = "6f1c2a3b-0000-4000-8000-0000000000e6";
const SECRETS: [&str; 4] = [TOKEN, MINTED, CHILD, RENEWED];

struct Run {
    code: i32,
    stdout: String,
    stderr: String,
}

/// A server that exchanges under `GRANT` and spawns `CHILD` for `life`
/// seconds, renews it as `RENEWED` (refusing `CHILD` from then on), or
/// refuses the spawn with `refusal`.
async fn spawn_server(refusal: Option<(i64, &'static str, Value)>, life: i64) -> Mock {
    spawn_server_with(refusal, None, life).await
}

/// As [`spawn_server`], refusing each `tokens.renew` with `renew_refusal`.
async fn spawn_server_with(
    refusal: Option<(i64, &'static str, Value)>,
    renew_refusal: Option<(i64, &'static str, Value)>,
    life: i64,
) -> Mock {
    let mut tools = CARBON_TOOLS.to_vec();
    tools.extend([
        "tokens.exchange",
        "tokens.spawn",
        "tokens.end_spawn",
        "tokens.renew",
        "seats.whoami",
        "sessions.report_usage",
        "items.create",
    ]);
    let revoked = Arc::new(Mutex::new(Vec::new()));
    let revoke = revoked.clone();
    Mock::builder()
        .tools(&tools)
        .accept(&[MINTED, CHILD, RENEWED])
        .revoked(revoked)
        .start(move |_, _| {
            handler(move |name, args| match (name, &refusal) {
                ("tokens.exchange", _) => Reply::Json(json!({
                    "access_token": MINTED,
                    "token_type": "Bearer",
                    "expires_in": 3600,
                    "expires_at": "2099-01-01T00:00:00Z",
                    "token_id": "6f1c2a3b-0000-4000-8000-0000000000b2",
                    "grant": {"id": GRANT, "seat": "coord"},
                    "session": {"id": "6f1c2a3b-0000-4000-8000-0000000000d4", "label": args["session_label"]}
                })),
                ("tokens.spawn", Some((code, message, data))) => {
                    Reply::Rpc(*code, message.to_string(), data.clone())
                }
                ("tokens.spawn", None) => {
                    let renewing = args.get("renew").is_some();
                    if renewing {
                        revoke.lock().unwrap().push(CHILD.to_string());
                    }
                    Reply::Json(json!({
                        "token_id": if renewing { RENEWED_ID } else { CHILD_ID },
                        "parent_token_id": "6f1c2a3b-0000-4000-8000-0000000000b2",
                        "renewed": renewing,
                        "seat": {"id": "6f1c2a3b-0000-4000-8000-0000000000f6", "key": "SEAT-9", "label": args.get("label").or(args.get("renew"))},
                        "parent_seat": {"id": "6f1c2a3b-0000-4000-8000-0000000000f7", "label": "coord"},
                        "session": {"id": "6f1c2a3b-0000-4000-8000-0000000000f8"},
                        "grant": GRANT,
                        "tools": ["lanes.get", "items.create"],
                        "expires_in": if renewing { 3600 } else { life },
                        "expires_at": "2099-01-01T00:00:00Z",
                        "live_children": 1,
                        "max_children": 2,
                        "secret": if renewing { RENEWED } else { CHILD }
                    }))
                }
                // Carbon SCM R8.18: the child renews itself.
                ("tokens.renew", _) if renew_refusal.is_some() => {
                    let (code, message, data) = renew_refusal.clone().unwrap();
                    Reply::Rpc(code, message.to_string(), data)
                }
                ("tokens.renew", _) => {
                    revoke.lock().unwrap().push(CHILD.to_string());
                    Reply::Json(json!({
                        "token_id": RENEWED_ID,
                        "parent_token_id": "6f1c2a3b-0000-4000-8000-0000000000b2",
                        "renewed": true,
                        "replaced_token_id": CHILD_ID,
                        "seat": {"id": "6f1c2a3b-0000-4000-8000-0000000000f6", "key": "SEAT-9", "label": "worker-a"},
                        "parent_seat": {"id": "6f1c2a3b-0000-4000-8000-0000000000f7", "label": "coord"},
                        "session": {"id": "6f1c2a3b-0000-4000-8000-0000000000f8"},
                        "parent_session": {"id": "6f1c2a3b-0000-4000-8000-0000000000d4"},
                        "grant": GRANT,
                        "tools": ["lanes.get", "items.create"],
                        "expires_in": 3600,
                        "expires_at": "2099-01-01T00:00:00Z",
                        "live_children": 1,
                        "max_children": 2,
                        "secret": RENEWED
                    }))
                }
                // zaru ITEM-988: the call a child's broker heartbeats its lease with.
                ("seats.whoami", _) => Reply::Json(json!({
                    "session": {"id": "6f1c2a3b-0000-4000-8000-0000000000f8", "lease_expires_at": "2099-01-01T00:00:00Z"}
                })),
                ("tokens.end_spawn", _) => Reply::Json(json!({
                    "token_id": args["token_id"], "seat": {"key": "SEAT-9"}, "ended": true, "already_ended": false
                })),
                _ => Reply::Json(json!({"tool": name, "arguments": args})),
            })
        })
        .await
}

/// Run the binary as a coordinator: the person's token in CARBON_TOKEN, and
/// the grant-backed profile `coord` in a config of its own.
async fn carbon(url: &str, args: &[&str]) -> (Run, tempfile::TempDir) {
    let tmp = tempfile::tempdir().unwrap();
    let cfg = tmp.path().join("config.toml");
    std::fs::write(
        &cfg,
        format!("[profiles.coord]\nserver = \"{url}\"\nworkspace = \"w-5\"\ngrant = \"{GRANT}\"\n"),
    )
    .unwrap();
    let args: Vec<String> = args.iter().map(|s| s.to_string()).collect();
    let cache = tmp.path().join("cache");
    let run = tokio::task::spawn_blocking(move || {
        let Output {
            status,
            stdout,
            stderr,
        } = Command::new(env!("CARGO_BIN_EXE_carbon"))
            .args(["--profile", "coord"])
            .args(&args)
            .env_remove("CARBON_WORKSPACE")
            .env_remove("CARBON_TREE")
            .env_remove("CARBON_INSTANCE")
            .env_remove("CARBON_SERVER")
            .env_remove("CARBON_PROFILE")
            .env("CARBON_TOKEN", TOKEN)
            .env("CARBON_KEYRING", "off")
            .env("CARBON_CONFIG", &cfg)
            .env("CARBON_CACHE_DIR", &cache)
            .output()
            .unwrap();
        Run {
            code: status.code().unwrap_or(-1),
            stdout: String::from_utf8_lossy(&stdout).into_owned(),
            stderr: String::from_utf8_lossy(&stderr).into_owned(),
        }
    })
    .await
    .unwrap();
    (run, tmp)
}

/// A harness script: it records what it was given into `out`, calls the CLI
/// (a command and a raw MCP tool) as the child, waits `pause` seconds, calls
/// again, speaks MCP through the proxy its `.mcp.json` names, and exits `code`.
fn harness(dir: &std::path::Path, out: &std::path::Path, pause: u32, code: i32) -> String {
    let script = dir.join("harness.sh");
    let bin = env!("CARGO_BIN_EXE_carbon");
    std::fs::write(
        &script,
        format!(
            r#"#!/bin/sh
set -e
out="{out}"
echo "dir=$CARBON_SPAWN_DIR" >> "$out"
echo "token_env=${{CARBON_TOKEN:-unset}}" >> "$out"
echo "profile=$CARBON_PROFILE seat=$CARBON_SEAT ws=$CARBON_WORKSPACE" >> "$out"
# POSIX ls, not GNU stat: the mode string reads alike on Linux and macOS.
echo "mode=$(ls -ld "$CARBON_SPAWN_DIR" | cut -c1-10)" >> "$out"
echo "socket=$(ls -l "$CARBON_SPAWN_DIR/broker.sock" | cut -c1-10)" >> "$out"
echo "--- files" >> "$out"; ls -A "$CARBON_SPAWN_DIR" >> "$out"
echo "--- config.toml" >> "$out"; cat "$CARBON_CONFIG" >> "$out"
cp "$CARBON_CONFIG" "$out.config.toml"
echo "--- mcp" >> "$out"; cat "$CARBON_MCP_CONFIG" >> "$out"
echo "--- every file" >> "$out"
for f in "$CARBON_SPAWN_DIR"/* "$CARBON_SPAWN_DIR"/.[!.]*; do [ -f "$f" ] && cat "$f" >> "$out"; done
"{bin}" lane get x
"{bin}" --json call items.create '{{"title":"by the child"}}'
sleep {pause}
"{bin}" --json call items.create '{{"title":"after a renewal"}}'
echo "--- proxy" >> "$out"
printf '%s\n' \
  '{{"jsonrpc":"2.0","id":1,"method":"initialize","params":{{"protocolVersion":"2025-06-18","capabilities":{{}},"clientInfo":{{"name":"h","version":"1"}}}}}}' \
  '{{"jsonrpc":"2.0","method":"notifications/initialized"}}' \
  '{{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{{"name":"items.create","arguments":{{"title":"through MCP"}}}}}}' \
  | "{bin}" --profile "$CARBON_PROFILE" mcp proxy >> "$out"
exit {code}
"#,
            out = out.display()
        ),
    )
    .unwrap();
    use std::os::unix::fs::PermissionsExt as _;
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    script.display().to_string()
}

/// The bearer token of each tools/call, by tool name.
fn bearers(mock: &Mock) -> Vec<(String, String)> {
    mock.requests()
        .into_iter()
        .filter(|s| s.method == "tools/call")
        .map(|s| {
            (
                s.body["params"]["name"].as_str().unwrap_or("").to_string(),
                s.headers.get("authorization").cloned().unwrap_or_default(),
            )
        })
        .collect()
}

#[tokio::test]
async fn a_child_outlives_its_first_token_and_ends_on_exit() {
    let mock = spawn_server(None, 12).await;
    let work = tempfile::tempdir().unwrap();
    let out = work.path().join("seen.txt");
    let script = harness(work.path(), &out, 8, 0);
    let (r, _cfg) = carbon(
        &mock.url,
        &[
            "spawn",
            "--seat",
            "worker-a",
            "--tools",
            "lanes.get,items.create",
            "--",
            &script,
        ],
    )
    .await;
    assert_eq!(r.code, 0, "{}\n{}", r.stdout, r.stderr);

    // The person's credential exchanges; the session's token spawns and
    // ends the child; the child renews itself with its own token (R13.21,
    // R8.18), and its calls carry its own token, the renewed one once its
    // first is renewed, which it never presents again. Heartbeats are
    // read apart.
    let beats = ["seats.whoami", "cortex.ground"];
    let all = bearers(&mock);
    let b: Vec<_> = all
        .iter()
        .filter(|(n, _)| !beats.contains(&n.as_str()))
        .cloned()
        .collect();
    let calls: Vec<(&str, &str)> = b.iter().map(|(n, t)| (n.as_str(), t.as_str())).collect();
    let bearer = |t: &str| format!("Bearer {t}");
    assert_eq!(
        calls,
        [
            ("tokens.exchange", bearer(TOKEN).as_str()),
            ("tokens.spawn", bearer(MINTED).as_str()),
            ("lanes.get", bearer(CHILD).as_str()),
            ("items.create", bearer(CHILD).as_str()),
            ("tokens.renew", bearer(CHILD).as_str()),
            ("items.create", bearer(RENEWED).as_str()),
            ("items.create", bearer(RENEWED).as_str()),
            ("tokens.end_spawn", bearer(RENEWED).as_str()),
        ],
        "{b:?}"
    );
    let tc: Vec<_> = mock
        .tool_calls()
        .into_iter()
        .filter(|(n, _)| !beats.contains(&n.as_str()))
        .collect();
    assert_eq!(tc[1].1["label"], "worker-a");
    assert_eq!(tc[1].1["harness"], "harness.sh");
    assert_eq!(tc[1].1["tools"], json!(["lanes.get", "items.create"]));
    assert!(tc[1].1.get("workspace").is_none(), "{:?}", tc[1].1);
    assert_eq!(tc[2].1["workspace"], "w-5");
    assert_eq!(tc[4].1, json!({}));
    // zaru ITEM-988: the broker heartbeats the child's lease with its own
    // token through seats.whoami, which every child holds, from the start;
    // never with a call a child may not hold.
    let child_beats: Vec<&str> = all
        .iter()
        .filter(|(n, _)| beats.contains(&n.as_str()))
        .filter(|(_, t)| *t == bearer(CHILD) || *t == bearer(RENEWED))
        .map(|(n, _)| n.as_str())
        .collect();
    assert!(
        !child_beats.is_empty(),
        "no heartbeat of the child: {all:?}"
    );
    assert!(child_beats.iter().all(|n| *n == "seats.whoami"), "{all:?}");
    assert_eq!(tc[6].1["title"], "through MCP");
    // carbon-scm ADR-0030 D6: what comes through the proxy is an agent's call
    // and takes a short answer. A command's own call says nothing about it.
    let says: Vec<Value> = mock
        .requests()
        .into_iter()
        .filter(|r| r.method == "tools/call" && r.body["params"]["name"] == "items.create")
        .map(|r| r.body["params"]["_meta"]["carbon-scm.com/answers"].clone())
        .collect();
    assert_eq!(says, [Value::Null, Value::Null, json!("short")]);
    // R13.21: the child ends itself, with its own token, by its current id.
    assert_eq!(tc[7].1, json!({"token_id": RENEWED_ID}));

    // Its environment, its profile and its MCP config hold no token; the
    // profile names its broker, and the MCP server is the proxy.
    let seen = std::fs::read_to_string(&out).unwrap();
    assert!(seen.contains("token_env=unset"), "{seen}");
    assert!(
        seen.contains("profile=worker-a seat=worker-a ws=w-5"),
        "{seen}"
    );
    assert!(seen.contains("mode=drwx------"), "{seen}");
    assert!(seen.contains("socket=srw-------"), "{seen}");
    assert!(
        seen.contains("--- files\n.mcp.json\nbroker.sock\nconfig.toml\n"),
        "{seen}"
    );
    assert!(seen.contains("[profiles.worker-a]"), "{seen}");
    assert!(seen.contains("broker = "), "{seen}");
    assert!(!seen.contains("grant"), "{seen}");
    assert!(seen.contains(r#""type": "stdio""#), "{seen}");
    assert!(
        seen.contains(r#""mcp","#) && seen.contains(r#""proxy""#),
        "{seen}"
    );
    assert!(!seen.contains("Authorization"), "{seen}");
    // The proxy answered the harness's MCP calls.
    let proxy = seen.split("--- proxy\n").nth(1).unwrap();
    let answers: Vec<Value> = proxy
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(answers.len(), 2, "{proxy}");
    assert_eq!(answers[0]["id"], 1);
    assert_eq!(answers[1]["id"], 2);
    for secret in SECRETS {
        assert!(!seen.contains(secret), "the child saw a secret: {seen}");
        assert!(
            !r.stdout.contains(secret),
            "stdout holds a secret: {}",
            r.stdout
        );
        assert!(
            !r.stderr.contains(secret),
            "stderr holds a secret: {}",
            r.stderr
        );
    }
    assert!(
        r.stderr
            .contains("child seat worker-a (SEAT-9) under coord"),
        "{}",
        r.stderr
    );
    assert!(
        r.stderr.contains(&format!("token {CHILD_ID}")),
        "{}",
        r.stderr
    );
    assert!(
        r.stderr.contains("child seat worker-a (SEAT-9) ended"),
        "{}",
        r.stderr
    );

    // The directory is gone, and with the broker gone the child's profile
    // fails closed, before any call.
    let dir = seen
        .lines()
        .find_map(|l| l.strip_prefix("dir="))
        .unwrap()
        .to_string();
    assert!(
        !std::path::Path::new(&dir).exists(),
        "{dir} was not removed"
    );
    let before = mock.requests().len();
    let child_cfg = format!("{}.config.toml", out.display());
    let after = tokio::task::spawn_blocking(move || {
        Command::new(env!("CARGO_BIN_EXE_carbon"))
            .args(["--profile", "worker-a", "lane", "get", "x"])
            .env_remove("CARBON_TOKEN")
            .env_remove("CARBON_SERVER")
            .env("CARBON_KEYRING", "off")
            .env("CARBON_CONFIG", child_cfg)
            .output()
            .unwrap()
    })
    .await
    .unwrap();
    assert_ne!(after.status.code(), Some(0));
    let err = String::from_utf8_lossy(&after.stderr);
    assert!(
        err.contains("token broker") && err.contains("is gone"),
        "{err}"
    );
    assert_eq!(mock.requests().len(), before, "a call left without a token");
}

/// The sentence R8.18 refuses a renewal with when the grant turned spawning off.
const SPAWN_OFF: &str = "This child's seat grant no longer allows spawning: its children run to their token's end and do not renew.";

#[tokio::test]
async fn a_refused_renewal_stops_the_broker_and_says_why() {
    // R13.21: when a renewal is refused, the broker stops answering on the
    // socket and stops with one sentence naming the child seat and the
    // server's reason; it does not try again.
    let mock = spawn_server_with(
        None,
        Some((-32002, SPAWN_OFF, json!({"fields": {"renew": "spawn_off"}}))),
        4,
    )
    .await;
    let work = tempfile::tempdir().unwrap();
    let out = work.path().join("seen.txt");
    let script = work.path().join("late.sh");
    let bin = env!("CARGO_BIN_EXE_carbon");
    std::fs::write(
        &script,
        format!(
            r#"#!/bin/sh
sleep 5
if "{bin}" lane get x 2>> "{out}"; then echo "after=answered" >> "{out}"; else echo "after=refused" >> "{out}"; fi
exit 0
"#,
            out = out.display()
        ),
    )
    .unwrap();
    use std::os::unix::fs::PermissionsExt as _;
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    let script = script.display().to_string();
    let (r, _cfg) = carbon(&mock.url, &["spawn", "--seat", "worker-a", "--", &script]).await;
    let seen = std::fs::read_to_string(&out).unwrap_or_default();
    assert!(seen.contains("after=refused"), "{seen}");
    assert!(
        r.stderr.contains("worker-a") && r.stderr.contains(SPAWN_OFF),
        "{}",
        r.stderr
    );
    let names: Vec<String> = mock.tool_calls().into_iter().map(|(n, _)| n).collect();
    assert_eq!(
        names.iter().filter(|n| *n == "tokens.renew").count(),
        1,
        "{names:?}"
    );
    assert!(!names.iter().any(|n| n == "lanes.get"), "{names:?}");
    // The child still ends, with its own token, which the refusal left alive.
    let b = bearers(&mock);
    assert_eq!(
        b.last().map(|(n, t)| (n.as_str(), t.as_str())),
        Some(("tokens.end_spawn", format!("Bearer {CHILD}").as_str())),
        "{b:?}"
    );
}

#[tokio::test]
async fn spawn_debug_never_traces_a_secret() {
    let mock = spawn_server(None, 4).await;
    let work = tempfile::tempdir().unwrap();
    let out = work.path().join("seen.txt");
    let script = harness(work.path(), &out, 3, 0);
    let (r, _cfg) = carbon(
        &mock.url,
        &["--debug", "spawn", "--seat", "worker-a", "--", &script],
    )
    .await;
    assert_eq!(r.code, 0, "{}", r.stderr);
    for secret in SECRETS {
        assert!(
            !r.stdout.contains(secret) && !r.stderr.contains(secret),
            "{}\n{}",
            r.stdout,
            r.stderr
        );
    }
}

#[tokio::test]
async fn spawn_ends_the_child_when_the_command_fails_and_answers_its_code() {
    let mock = spawn_server(None, 3600).await;
    let work = tempfile::tempdir().unwrap();
    let out = work.path().join("seen.txt");
    let script = harness(work.path(), &out, 0, 3);
    let (r, _cfg) = carbon(&mock.url, &["spawn", "--seat", "worker-b", "--", &script]).await;
    assert_eq!(r.code, 3, "{}", r.stderr);
    let names: Vec<String> = mock.tool_calls().into_iter().map(|(n, _)| n).collect();
    assert_eq!(
        names.last().map(String::as_str),
        Some("tokens.end_spawn"),
        "{names:?}"
    );
    // A token of an hour is not renewed in a short run.
    assert_eq!(
        names.iter().filter(|n| *n == "tokens.spawn").count(),
        1,
        "{names:?}"
    );
}

/// Carbon Forge ADR-0234 D7 (zaru ITEM-894): the child's harness appends its
/// usage to the file `CARBON_USAGE_FILE` names, and each line is reported as
/// the child's own session, with the child's own token. A line that is no
/// report is skipped by name, and the last line needs no newline once the
/// command has ended.
#[tokio::test]
async fn the_usage_a_child_leaves_is_reported_as_the_child() {
    let mock = spawn_server(None, 3600).await;
    let work = tempfile::tempdir().unwrap();
    let script = work.path().join("usage.sh");
    std::fs::write(
        &script,
        r#"#!/bin/sh
echo '{"input_tokens":10,"output_tokens":2}' >> "$CARBON_USAGE_FILE"
echo 'not json' >> "$CARBON_USAGE_FILE"
printf '%s' '{"input_tokens":3,"output_tokens":1}' >> "$CARBON_USAGE_FILE"
exit 0
"#,
    )
    .unwrap();
    use std::os::unix::fs::PermissionsExt as _;
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    let script = script.display().to_string();
    let (r, _cfg) = carbon(&mock.url, &["spawn", "--seat", "worker-a", "--", &script]).await;
    assert_eq!(r.code, 0, "{}", r.stderr);
    let reports: Vec<Value> = mock
        .tool_calls()
        .into_iter()
        .filter(|(n, _)| n == "sessions.report_usage")
        .map(|(_, args)| args)
        .collect();
    assert_eq!(
        reports,
        [
            json!({"input_tokens": 10, "output_tokens": 2, "workspace": "w-5",
                   "idempotency_key": format!("spawn-{CHILD_ID}-0")}),
            json!({"input_tokens": 3, "output_tokens": 1, "workspace": "w-5",
                   "idempotency_key": format!("spawn-{CHILD_ID}-47")}),
        ],
        "{}",
        r.stderr
    );
    assert!(
        r.stderr.contains("usage line at byte 38"),
        "the skipped line is named: {}",
        r.stderr
    );
    // As the child, and before its token goes.
    let b = bearers(&mock);
    let child = format!("Bearer {CHILD}");
    assert!(
        b.iter()
            .filter(|(n, _)| n == "sessions.report_usage")
            .all(|(_, t)| *t == child),
        "{b:?}"
    );
    assert_eq!(
        b.last().map(|(n, _)| n.as_str()),
        Some("tokens.end_spawn"),
        "{b:?}"
    );
}

/// Runs `lines` as a child's command, and answers the input tokens the server
/// was told of, in order, and what carbon said.
async fn reported_input(lines: &str) -> (Vec<Value>, String) {
    use std::os::unix::fs::PermissionsExt as _;
    let mock = spawn_server(None, 3600).await;
    let work = tempfile::tempdir().unwrap();
    let script = work.path().join("usage.sh");
    std::fs::write(&script, format!("#!/bin/sh\n{lines}\nexit 0\n")).unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    let script = script.display().to_string();
    let (r, _cfg) = carbon(&mock.url, &["spawn", "--seat", "worker-a", "--", &script]).await;
    assert_eq!(r.code, 0, "{}", r.stderr);
    let told = mock
        .tool_calls()
        .into_iter()
        .filter(|(n, _)| n == "sessions.report_usage")
        .map(|(_, args)| args["input_tokens"].clone())
        .collect();
    (told, r.stderr)
}

/// zaru ITEM-2267: carbon makes the usage file and reads that file only,
/// whatever its name leads to later.
#[tokio::test]
async fn only_the_usage_file_carbon_made_is_read() {
    let (told, said) = reported_input(
        r#"echo '{"input_tokens":10}' >> "$CARBON_USAGE_FILE"
echo '{"input_tokens":99}' > "$CARBON_SPAWN_DIR/other"
ln -sf "$CARBON_SPAWN_DIR/other" "$CARBON_USAGE_FILE""#,
    )
    .await;
    assert_eq!(told, [json!(10)], "{said}");
}

/// zaru ITEM-2267: one read takes a bounded part of the usage file.
#[tokio::test]
async fn a_usage_line_past_the_bound_is_skipped_by_name() {
    let (told, said) = reported_input(
        r#"echo '{"input_tokens":10}' >> "$CARBON_USAGE_FILE"
head -c 1100000 /dev/zero | tr '\0' x >> "$CARBON_USAGE_FILE""#,
    )
    .await;
    assert_eq!(told, [json!(10)], "{said}");
    assert!(
        said.contains("from byte 20 on, the usage of child seat worker-a is not reported"),
        "{said}"
    );
}

#[tokio::test]
async fn a_refused_spawn_runs_nothing() {
    let mock = spawn_server(
        Some((
            -32005,
            "This session is at its seat grant's cap of 2 live children, with 2 live: worker-a, worker-b. End one before spawning another, or ask the grant's holder to raise the cap.",
            json!({"fields": {"max_children": "reached"}}),
        )),
        3600,
    )
    .await;
    let work = tempfile::tempdir().unwrap();
    let out = work.path().join("seen.txt");
    let script = harness(work.path(), &out, 0, 0);
    let (r, _cfg) = carbon(&mock.url, &["spawn", "--seat", "worker-c", "--", &script]).await;
    assert_eq!(r.code, 1, "{}", r.stderr);
    assert!(r.stderr.contains("cap of 2 live children"), "{}", r.stderr);
    assert!(!out.exists(), "the harness ran");
    let names: Vec<String> = mock.tool_calls().into_iter().map(|(n, _)| n).collect();
    assert_eq!(names, ["tokens.exchange", "tokens.spawn"]);
}

/// A spawn opens the child's session on a seat too, and one refused because
/// that seat is busy made nothing.
#[tokio::test]
async fn a_spawn_that_finds_its_seat_busy_is_sent_again() {
    let mock = spawn_server(None, 3600).await;
    mock.changes.seat_is_busy("tokens.spawn", 1);
    let work = tempfile::tempdir().unwrap();
    let out = work.path().join("seen.txt");
    let script = harness(work.path(), &out, 0, 0);
    let (r, _cfg) = carbon(&mock.url, &["spawn", "--seat", "worker-a", "--", &script]).await;
    assert_eq!(r.code, 0, "{}", r.stderr);
    let spawns = spawn_args(&mock);
    assert_eq!(spawns.len(), 2, "{spawns:?}");
    assert_eq!(spawns[0], spawns[1]);
}

/// The `tokens.spawn` arguments the server was sent, in order.
fn spawn_args(mock: &Mock) -> Vec<Value> {
    mock.tool_calls()
        .into_iter()
        .filter(|(n, _)| n == "tokens.spawn")
        .map(|(_, a)| a)
        .collect()
}

// Carbon SCM R8.15a, carbon-scm ADR-0015 (DEC-15), Carbon Forge ADR-0243 D5:
// a child is spawned with its brief, in the same act; a renewal keeps it.
#[tokio::test]
async fn spawn_sends_its_brief_once_and_never_on_a_renewal() {
    let mock = spawn_server(None, 4).await;
    let work = tempfile::tempdir().unwrap();
    let out = work.path().join("seen.txt");
    let script = harness(work.path(), &out, 3, 0);
    let (r, _cfg) = carbon(
        &mock.url,
        &[
            "spawn", "--seat", "worker-a", "--brief", "ITEM-12", "--", &script,
        ],
    )
    .await;
    assert_eq!(r.code, 0, "{}", r.stderr);
    let spawns = spawn_args(&mock);
    assert_eq!(
        spawns[0]["brief"],
        json!({"target_kind": "record", "target": "ITEM-12"}),
        "{spawns:?}"
    );
    // A renewal is tokens.renew (R13.21), which takes no argument: the
    // brief is sent once, with the spawn.
    assert_eq!(spawns.len(), 1, "{spawns:?}");
    let renewals: Vec<Value> = mock
        .tool_calls()
        .into_iter()
        .filter(|(n, _)| n == "tokens.renew")
        .map(|(_, a)| a)
        .collect();
    assert!(!renewals.is_empty(), "no renewal in the run");
    for renewal in &renewals {
        assert_eq!(renewal, &json!({}), "{renewal}");
    }
}

#[tokio::test]
async fn a_page_brief_names_its_heading() {
    let mock = spawn_server(None, 3600).await;
    let (r, _cfg) = carbon(
        &mock.url,
        &[
            "spawn",
            "--seat",
            "worker-b",
            "--brief",
            "plans/the-job#The rules",
            "--",
            "true",
        ],
    )
    .await;
    assert_eq!(r.code, 0, "{}", r.stderr);
    assert_eq!(
        spawn_args(&mock)[0]["brief"],
        json!({
            "target_kind": "page",
            "target": "plans/the-job",
            "anchor": "The rules"
        })
    );
    // A record by id; no brief sends none.
    let mock = spawn_server(None, 3600).await;
    let id = "6f1c2a3b-0000-4000-8000-0000000000c3";
    let (r, _cfg) = carbon(
        &mock.url,
        &["spawn", "--seat", "worker-c", "--brief", id, "--", "true"],
    )
    .await;
    assert_eq!(r.code, 0, "{}", r.stderr);
    assert_eq!(
        spawn_args(&mock)[0]["brief"],
        json!({"target_kind": "record", "target": id})
    );
    let mock = spawn_server(None, 3600).await;
    let (r, _cfg) = carbon(&mock.url, &["spawn", "--seat", "worker-d", "--", "true"]).await;
    assert_eq!(r.code, 0, "{}", r.stderr);
    assert!(spawn_args(&mock)[0].get("brief").is_none());
}

// --brief-workspace names the workspace the brief is in, by slug or UUID,
// when it is not the child seat's own (zaru ITEM-1019).
#[tokio::test]
async fn a_brief_elsewhere_names_its_workspace() {
    let ws = "9cdb44d4-8f08-4972-9482-2f1b895ee432";
    for (brief, workspace, want) in [
        (
            "plans/the-job#The rules",
            "operations",
            json!({
                "target_kind": "page",
                "target": "plans/the-job",
                "anchor": "The rules",
                "target_workspace": {"workspace": "operations"}
            }),
        ),
        (
            "ITEM-12",
            ws,
            json!({
                "target_kind": "record",
                "target": "ITEM-12",
                "target_workspace": {"workspace": ws}
            }),
        ),
    ] {
        let mock = spawn_server(None, 3600).await;
        let (r, _cfg) = carbon(
            &mock.url,
            &[
                "spawn",
                "--seat",
                "worker-e",
                "--brief",
                brief,
                "--brief-workspace",
                workspace,
                "--",
                "true",
            ],
        )
        .await;
        assert_eq!(r.code, 0, "{brief}: {}", r.stderr);
        assert_eq!(spawn_args(&mock)[0]["brief"], want);
    }
    // A blank workspace is refused before any call.
    let mock = spawn_server(None, 3600).await;
    let (r, _cfg) = carbon(
        &mock.url,
        &[
            "spawn",
            "--seat",
            "w",
            "--brief",
            "ITEM-12",
            "--brief-workspace",
            " ",
            "--",
            "true",
        ],
    )
    .await;
    assert_eq!(r.code, 1, "{}", r.stderr);
    assert!(r.stderr.contains("--brief-workspace"), "{}", r.stderr);
    assert!(mock.tool_calls().is_empty(), "{:?}", mock.tool_calls());
}

#[tokio::test]
async fn a_bad_brief_is_refused_before_any_call() {
    let mock = spawn_server(None, 3600).await;
    // --brief-workspace says where the brief is: without a brief it is a
    // usage error.
    let (r, _cfg) = carbon(
        &mock.url,
        &[
            "spawn",
            "--seat",
            "w",
            "--brief-workspace",
            "ops",
            "--",
            "true",
        ],
    )
    .await;
    assert_eq!(r.code, 2, "{}", r.stderr);
    assert!(r.stderr.contains("--brief"), "{}", r.stderr);
    for bad in ["#The rules", "plans/the-job#", " "] {
        let (r, _cfg) = carbon(
            &mock.url,
            &["spawn", "--seat", "w", "--brief", bad, "--", "true"],
        )
        .await;
        assert_eq!(r.code, 1, "{bad:?}: {}", r.stderr);
        assert!(r.stderr.contains("--brief"), "{bad:?}: {}", r.stderr);
    }
    assert!(mock.tool_calls().is_empty(), "{:?}", mock.tool_calls());
}

#[tokio::test]
async fn spawn_needs_a_grant_backed_profile_and_a_good_reach() {
    let mock = spawn_server(None, 3600).await;
    let (r, _cfg) = carbon(
        &mock.url,
        &["--profile", "default", "spawn", "--seat", "w", "--", "true"],
    )
    .await;
    assert_ne!(r.code, 0);
    let (r, _cfg) = carbon(
        &mock.url,
        &["spawn", "--seat", "w", "--reach", "w-5:apps", "--", "true"],
    )
    .await;
    assert_eq!(r.code, 1, "{}", r.stderr);
    assert!(
        r.stderr
            .contains("name <uuid>, or <uuid>:<tree_path>:<lane>"),
        "{}",
        r.stderr
    );
    let (r, _cfg) = carbon(&mock.url, &["spawn", "--seat", "Not_A_Label", "--", "true"]).await;
    assert_eq!(r.code, 2, "{}", r.stderr);
}

// Carbon SCM R8.15b, R8.17a and R13.20a (carbon-scm ADR-0016, DEC-16
// clause 6): a person accepts every seat an agent makes or retires. The
// spawn is proposed and runs nothing until it is accepted; a rejection
// stops the client with the server's sentence; an end is proposed too.

/// How the person decides the proposed child seat.
#[derive(Clone, Copy)]
enum Decision {
    Accept,
    Reject,
    Never,
}

/// The reply of a spawn whose child seat waits on a person.
fn proposed_reply() -> Reply {
    Reply::Json(json!({
        "proposed": true,
        "proposal": {"id": "6f1c2a3b-0000-4000-8000-0000000000c7", "key": "PROP-7", "status": "waiting"},
        "label": "worker-a",
        "parent_seat": {"id": "6f1c2a3b-0000-4000-8000-0000000000f7", "label": "coord"},
        "minted": false,
        "message": "Child seat worker-a is proposed as PROP-7 and waits on a person's acceptance; nothing was minted. Call tokens.spawn with proposal PROP-7 to start it once it is accepted."
    }))
}

/// A server that proposes the child seat, answers the first poll still
/// waiting, then decides it, and proposes the child's retirement on its end.
async fn proposing_server(decision: Decision) -> Mock {
    let mut tools = CARBON_TOOLS.to_vec();
    tools.extend([
        "tokens.exchange",
        "tokens.spawn",
        "tokens.end_spawn",
        "tokens.renew",
        "seats.whoami",
        "items.create",
    ]);
    let polls = Arc::new(Mutex::new(0u32));
    Mock::builder()
        .tools(&tools)
        .accept(&[MINTED, CHILD])
        .start(move |_, _| {
            let polls = polls.clone();
            handler(move |name, args| match name {
                "tokens.exchange" => Reply::Json(json!({
                    "access_token": MINTED,
                    "token_type": "Bearer",
                    "expires_in": 3600,
                    "expires_at": "2099-01-01T00:00:00Z",
                    "token_id": "6f1c2a3b-0000-4000-8000-0000000000b2",
                    "grant": {"id": GRANT, "seat": "coord"},
                    "session": {"id": "6f1c2a3b-0000-4000-8000-0000000000d4", "label": args["session_label"]}
                })),
                "tokens.spawn" if args.get("label").is_some() => proposed_reply(),
                "tokens.spawn" => {
                    let mut n = polls.lock().unwrap();
                    *n += 1;
                    match (decision, *n) {
                        (Decision::Never, _) | (_, 1) => proposed_reply(),
                        (Decision::Reject, _) => Reply::Rpc(
                            -32005,
                            "Proposal PROP-7 was rejected: child seat worker-a was not made."
                                .into(),
                            json!({"fields": {"proposal": "rejected"}}),
                        ),
                        (Decision::Accept, _) => Reply::Json(json!({
                            "token_id": CHILD_ID,
                            "parent_token_id": "6f1c2a3b-0000-4000-8000-0000000000b2",
                            "renewed": false,
                            "seat": {"id": "6f1c2a3b-0000-4000-8000-0000000000f6", "key": "SEAT-9", "label": "worker-a"},
                            "parent_seat": {"id": "6f1c2a3b-0000-4000-8000-0000000000f7", "label": "coord"},
                            "session": {"id": "6f1c2a3b-0000-4000-8000-0000000000f8"},
                            "grant": GRANT,
                            "tools": ["lanes.get", "items.create"],
                            "expires_in": 3600,
                            "expires_at": "2099-01-01T00:00:00Z",
                            "live_children": 1,
                            "max_children": 2,
                            "secret": CHILD
                        })),
                    }
                }
                "seats.whoami" => Reply::Json(json!({
                    "session": {"id": "6f1c2a3b-0000-4000-8000-0000000000f8", "lease_expires_at": "2099-01-01T00:00:00Z"}
                })),
                "tokens.end_spawn" => Reply::Json(json!({
                    "token_id": args["token_id"],
                    "seat": {"id": "6f1c2a3b-0000-4000-8000-0000000000f6", "key": "SEAT-9", "label": "worker-a"},
                    "ended": false,
                    "already_ended": false,
                    "suspended": true,
                    "proposal": {"id": "6f1c2a3b-0000-4000-8000-0000000000c8", "key": "PROP-8", "status": "waiting"},
                    "message": "Retiring child seat worker-a is proposed as PROP-8 and waits on a person's acceptance; its session is closed and its token revoked."
                })),
                _ => Reply::Json(json!({"tool": name, "arguments": args})),
            })
        })
        .await
}

#[tokio::test]
async fn a_proposed_spawn_waits_for_acceptance_then_runs_and_reports_the_retirement() {
    let mock = proposing_server(Decision::Accept).await;
    let work = tempfile::tempdir().unwrap();
    let out = work.path().join("seen.txt");
    let script = harness(work.path(), &out, 0, 0);
    let (r, _cfg) = carbon(
        &mock.url,
        &[
            "spawn",
            "--seat",
            "worker-a",
            "--interval",
            "1",
            "--",
            &script,
        ],
    )
    .await;
    assert_eq!(r.code, 0, "{}", r.stderr);
    assert!(r.stderr.contains("is proposed as PROP-7"), "{}", r.stderr);
    assert!(out.exists(), "the harness never ran");
    let sent = spawn_args(&mock);
    assert_eq!(sent.len(), 3, "{sent:?}");
    assert_eq!(sent[0]["label"], "worker-a");
    for poll in &sent[1..] {
        assert_eq!(poll["proposal"], "PROP-7", "{poll}");
        assert!(poll.get("label").is_none(), "{poll}");
    }
    // The end is proposed too, and the client says so.
    assert!(
        r.stderr
            .contains("Retiring child seat worker-a is proposed as PROP-8"),
        "{}",
        r.stderr
    );
    for secret in SECRETS {
        assert!(!r.stdout.contains(secret) && !r.stderr.contains(secret));
    }
}

#[tokio::test]
async fn a_rejected_spawn_runs_nothing_and_says_why() {
    let mock = proposing_server(Decision::Reject).await;
    let work = tempfile::tempdir().unwrap();
    let out = work.path().join("seen.txt");
    let script = harness(work.path(), &out, 0, 0);
    let (r, _cfg) = carbon(
        &mock.url,
        &[
            "spawn",
            "--seat",
            "worker-a",
            "--interval",
            "1",
            "--",
            &script,
        ],
    )
    .await;
    assert_eq!(r.code, 1, "{}", r.stderr);
    assert!(
        r.stderr
            .contains("Proposal PROP-7 was rejected: child seat worker-a was not made."),
        "{}",
        r.stderr
    );
    assert!(!out.exists(), "the harness ran");
    assert!(
        !mock
            .tool_calls()
            .iter()
            .any(|(n, _)| n == "tokens.end_spawn"),
        "nothing was started, so nothing is ended"
    );
}

#[tokio::test]
async fn a_spawn_still_waiting_at_its_deadline_runs_nothing_and_says_how_to_resume() {
    let mock = proposing_server(Decision::Never).await;
    let work = tempfile::tempdir().unwrap();
    let out = work.path().join("seen.txt");
    let script = harness(work.path(), &out, 0, 0);
    let (r, _cfg) = carbon(
        &mock.url,
        &[
            "spawn",
            "--seat",
            "worker-a",
            "--interval",
            "1",
            "--wait",
            "2",
            "--",
            &script,
        ],
    )
    .await;
    assert_eq!(r.code, 1, "{}", r.stderr);
    assert!(r.stderr.contains("PROP-7 still waits"), "{}", r.stderr);
    assert!(r.stderr.contains("--proposal PROP-7"), "{}", r.stderr);
    assert!(!out.exists(), "the harness ran");
}
