//! The `carbon` binary end to end against the in-process mock server.

mod common;

use std::path::Path;
use std::process::{Command, Output};

use common::{CARBON_TOOLS, Mock, Reply, TOKEN, echo, handler};
use serde_json::{Value, json};

struct Run {
    code: i32,
    stdout: String,
    stderr: String,
}

/// A cache directory no other run has used, so version notices start unseen.
fn fresh_cache_dir() -> std::path::PathBuf {
    use std::sync::atomic::{AtomicU64, Ordering};
    static N: AtomicU64 = AtomicU64::new(0);
    std::env::temp_dir().join(format!(
        "carbon-test-cache-{}-{}",
        std::process::id(),
        N.fetch_add(1, Ordering::Relaxed)
    ))
}

/// Run the binary off the async runtime, with a clean environment: the token
/// in CARBON_TOKEN, no keychain, a config path that does not exist.
async fn carbon(server: &str, args: &[&str], extra_env: &[(&str, &str)]) -> Run {
    carbon_in(server, None, args, extra_env).await
}

/// [`carbon`], run in `cwd`.
async fn carbon_in(
    server: &str,
    cwd: Option<&Path>,
    args: &[&str],
    extra_env: &[(&str, &str)],
) -> Run {
    let cwd = cwd.map(Path::to_path_buf);
    let server = server.to_string();
    let args: Vec<String> = args.iter().map(|s| s.to_string()).collect();
    let extra: Vec<(String, String)> = extra_env
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
    tokio::task::spawn_blocking(move || {
        let cfg =
            std::env::temp_dir().join(format!("carbon-test-no-config-{}", std::process::id()));
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_carbon"));
        cmd.args(&args)
            .env_remove("CARBON_WORKSPACE")
            .env_remove("CARBON_TREE")
            .env_remove("CARBON_INSTANCE")
            .env_remove("CARBON_HARNESS")
            .env_remove("CARBON_MODEL")
            .env("CARBON_SERVER", &server)
            .env("CARBON_TOKEN", TOKEN)
            .env("CARBON_KEYRING", "off")
            .env("CARBON_CONFIG", cfg.join("config.toml"))
            .env("CARBON_CACHE_DIR", fresh_cache_dir())
            // No test reaches the network: the release index is not served here.
            .env("CARBON_SITE_URL", "http://127.0.0.1:9");
        for (k, v) in &extra {
            cmd.env(k, v);
        }
        if let Some(d) = &cwd {
            cmd.current_dir(d);
        }
        let Output {
            status,
            stdout,
            stderr,
        } = cmd.output().unwrap();
        let out = String::from_utf8_lossy(&stdout).into_owned();
        if status.success() {
            common::check_json_shape(&args, &out);
        }
        Run {
            code: status.code().unwrap_or(-1),
            stdout: out,
            stderr: String::from_utf8_lossy(&stderr).into_owned(),
        }
    })
    .await
    .unwrap()
}

async fn echo_server() -> Mock {
    Mock::builder()
        .tools(CARBON_TOOLS)
        .schema("trees.get", scoped_schema(&["path_or_id"]))
        .start(|_, _| echo())
        .await
}

/// A tool schema declaring these properties plus `workspace` and
/// `instance`, as a server's scoped tools do.
fn scoped_schema(props: &[&str]) -> Value {
    let mut p = serde_json::Map::new();
    for k in props.iter().chain(["workspace", "instance"].iter()) {
        p.insert((*k).to_string(), json!({"type": "string"}));
    }
    json!({"type": "object", "additionalProperties": false, "properties": p})
}

#[tokio::test]
async fn every_command_passes_the_workspace() {
    let mock = echo_server().await;
    let runs: Vec<Vec<&str>> = vec![
        vec!["-w", "ws-9", "--tree", "repos/x", "tree", "get", "--json"],
        vec!["-w", "ws-9", "--tree", "repos/x", "tree", "grep", "fn main"],
        vec!["-w", "ws-9", "lane", "get", "cli/initial"],
        vec!["-w", "ws-9", "lane", "list", "--status", "all"],
        vec![
            "-w",
            "ws-9",
            "lane",
            "land",
            "cli/initial",
            "--intent",
            "ship",
        ],
        vec!["-w", "ws-9", "cut", "v1"],
        vec!["-w", "ws-9", "cut", "notes", "--to", "v1"],
        vec![
            "-w", "ws-9", "--tree", "repos/x", "archive", "verify", "--cut", "v1",
        ],
        vec![
            "-w",
            "ws-9",
            "call",
            "trees.get",
            "--json",
            "{\"path_or_id\":\"x\"}",
        ],
    ];
    for args in &runs {
        let r = carbon(&mock.url, args, &[]).await;
        assert_eq!(r.code, 0, "{args:?}: {}", r.stderr);
    }
    let calls = mock.tool_calls();
    // `lane land` reads the lane first, for the moved-under notice (ADR-0007 D3).
    assert_eq!(calls.len(), runs.len() + 1);
    for (tool, args) in &calls {
        assert_eq!(args["workspace"], "ws-9", "{tool} {args}");
    }
    let names: Vec<&str> = calls.iter().map(|(t, _)| t.as_str()).collect();
    assert_eq!(
        names,
        vec![
            "trees.get",
            "trees.grep",
            "lanes.get",
            "lanes.list",
            "lanes.get",
            "lanes.land",
            "snapshots.cut",
            "cuts.notes",
            "archives.verify",
            "trees.get"
        ]
    );
    assert_eq!(calls[3].1["status"], "all");
    assert_eq!(calls[6].1["name"], "v1");
    assert_eq!(calls[8].1["cut"], "v1");
}

/// A code the server answered with its grounding goes with every call of the
/// command it is given on. The next command is sent without it, and nothing
/// on the disk holds it.
#[tokio::test]
async fn a_grounding_code_goes_with_the_command_it_is_given_on_and_is_not_kept() {
    let mock = echo_server().await;
    let cache = tempfile::tempdir().unwrap();
    let env = [("CARBON_CACHE_DIR", cache.path().to_str().unwrap())];
    let plain = [
        "-w",
        "ws-9",
        "lane",
        "land",
        "cli/initial",
        "--intent",
        "ship",
    ];
    let mut with = plain.to_vec();
    with.extend(["--grounding-code", "K7QX2"]);
    for args in [&with[..], &plain[..]] {
        let r = carbon(&mock.url, args, &env).await;
        assert_eq!(r.code, 0, "{args:?}: {}", r.stderr);
    }
    let codes: Vec<Value> = mock
        .requests()
        .into_iter()
        .filter(|r| r.method == "tools/call")
        .map(|r| r.body["params"]["_meta"]["grounding_code"].clone())
        .collect();
    // `lane land` reads the lane first.
    let given = json!("K7QX2");
    assert_eq!(codes, [given.clone(), given, Value::Null, Value::Null]);
    for (_, args) in mock.tool_calls() {
        assert!(args.get("grounding_code").is_none(), "{args}");
    }
    let mut folders = vec![cache.path().to_path_buf()];
    while let Some(folder) = folders.pop() {
        for entry in std::fs::read_dir(folder).unwrap().flatten() {
            if entry.path().is_dir() {
                folders.push(entry.path());
            } else {
                let held = std::fs::read(entry.path()).unwrap();
                assert!(!String::from_utf8_lossy(&held).contains("K7QX2"));
            }
        }
    }
}

/// A server may answer a notice to every caller in place of a tool's result
/// and carry nothing out (Carbon Forge, zaru ITEM-1814). Every command, not
/// only `call`, prints it on stdout and exits with a code of its own, so a
/// script never takes it as done; carbon sends the call once and never
/// closes the notice.
#[tokio::test]
async fn a_held_call_prints_the_notice_and_exits_with_its_own_code() {
    let notice = json!({
        "message": "NOT CARRIED OUT: a deploy is running",
        "notice_instead_of_result": true,
        "close_with": {"tool": "broadcasts.ack", "arguments": {"broadcasts": ["b-1"]}},
    });
    let answer = notice.clone();
    let mock = Mock::builder()
        .tools(CARBON_TOOLS)
        .schema("trees.get", scoped_schema(&["path_or_id"]))
        .start(move |_, _| handler(move |_, _| Reply::Json(answer.clone())))
        .await;
    let runs: [&[&str]; 3] = [
        &["-w", "ws-9", "call", "trees.get", "{\"path_or_id\":\"x\"}"],
        &["-w", "ws-9", "lane", "get", "cli/initial"],
        &["-w", "ws-9", "--tree", "repos/x", "tree", "get", "--json"],
    ];
    for (i, args) in runs.into_iter().enumerate() {
        let r = carbon(&mock.url, args, &[]).await;
        assert_eq!(r.code, 75, "{args:?}: {}", r.stderr);
        let out: Value = serde_json::from_str(&r.stdout).unwrap();
        assert_eq!(out, notice, "{args:?}");
        assert!(r.stderr.contains("was not carried out"), "{}", r.stderr);
        assert_eq!(mock.tool_calls().len(), i + 1, "sent once, nothing closed");
    }
}

/// A write refused for its base exits with a code of its own and says what to
/// do next, so a script tells "read it again" and "name what you read" from
/// any other error. With `--json` the code and the fields a retry needs are
/// beside the message.
#[tokio::test]
async fn a_write_refused_for_its_base_exits_with_its_own_code() {
    for (rpc, name, exit, hint) in [
        (-32004, "stale_base", 4, "hint: nothing was written; read"),
        (
            -32602,
            "base_required",
            5,
            "hint: nothing was written; name",
        ),
    ] {
        let mock = Mock::builder()
            .tools(CARBON_TOOLS)
            .start(move |_, _| {
                handler(move |_, _| {
                    Reply::Rpc(
                        rpc,
                        "a.ts is refused".into(),
                        json!({"code": name, "fields": {"current_revision_id": "9"}}),
                    )
                })
            })
            .await;
        let args = [
            "call",
            "lanes.create",
            r#"{"workspace":"w-1","label":"x"}"#,
            "--json",
        ];
        let r = carbon(&mock.url, &args, &[]).await;
        assert_eq!(r.code, exit, "{name}: {}", r.stderr);
        assert!(r.stderr.contains("a.ts is refused"), "{}", r.stderr);
        assert!(r.stderr.contains(hint), "{}", r.stderr);
        let out: Value = serde_json::from_str(&r.stdout).unwrap();
        assert_eq!(out["code"], name);
        assert_eq!(out["fields"]["current_revision_id"], "9");
    }
}

/// A workspace the credential cannot act in is refused by the server in
/// one sentence, whatever the reason. The CLI adds what to do about it: the
/// token's permissions decide, so widen them or use another credential.
#[tokio::test]
async fn a_refused_workspace_says_the_tokens_permissions_dont_reach_it() {
    let mock = Mock::builder()
        .tools(CARBON_TOOLS)
        .start(|_, _| {
            handler(|_, _| Reply::Error("You are not a member of that workspace.".into()))
        })
        .await;
    let r = carbon(&mock.url, &["-w", "ws-9", "tree", "get", "x"], &[]).await;
    assert_ne!(r.code, 0);
    assert!(
        r.stderr.contains("You are not a member of that workspace."),
        "{}",
        r.stderr
    );
    assert!(
        r.stderr
            .contains("hint: this token's permissions don't reach that workspace"),
        "{}",
        r.stderr
    );
    // Any other refusal carries no such hint.
    let other = Mock::builder()
        .tools(CARBON_TOOLS)
        .start(|_, _| handler(|_, _| Reply::Error("Tree not found.".into())))
        .await;
    let r = carbon(&other.url, &["-w", "ws-9", "tree", "get", "x"], &[]).await;
    assert_ne!(r.code, 0);
    assert!(!r.stderr.contains("don't reach"), "{}", r.stderr);
}

/// carbon-scm ITEM-4: a workspace out of reach is refused naming the
/// profile and server the call used, and the configured profiles set to that
/// workspace, read from the config with no server call.
#[tokio::test]
async fn an_out_of_reach_workspace_names_the_profile_server_and_profiles_set_to_it() {
    let mock = Mock::builder()
        .tools(CARBON_TOOLS)
        .start(|_, _| {
            handler(|_, _| Reply::Error("You are not a member of that workspace.".into()))
        })
        .await;
    let (_tmp, cfg) = config_with(
        "workspace = \"w-a\"\n\n[profiles.ops]\nserver = \"https://ops.invalid/api/mcp\"\nworkspace = \"w-b\"\n\n[profiles.other]\nworkspace = \"w-c\"\n",
    );
    let r = carbon(
        &mock.url,
        &["-w", "w-b", "lane", "get", "x"],
        &[("CARBON_CONFIG", cfg.as_str())],
    )
    .await;
    assert_eq!(r.code, 1, "{}", r.stderr);
    assert!(
        r.stderr.contains(&format!(
            "workspace w-b is out of reach of profile `default` at {}",
            mock.url
        )),
        "{}",
        r.stderr
    );
    assert!(
        r.stderr
            .contains("profiles set to workspace w-b: `ops` at https://ops.invalid/api/mcp"),
        "{}",
        r.stderr
    );
    assert!(!r.stderr.contains("`other`"), "{}", r.stderr);
    // Exactly one call: the profiles come from the config, not the server.
    assert_eq!(mock.tool_calls().len(), 1);
    // No profile set to it: the refusal says so.
    let r = carbon(
        &mock.url,
        &["-w", "w-z", "lane", "get", "x"],
        &[("CARBON_CONFIG", cfg.as_str())],
    )
    .await;
    assert!(
        r.stderr
            .contains("no configured profile is set to workspace w-z"),
        "{}",
        r.stderr
    );
    // `carbon call` names the workspace its arguments name.
    let r = carbon(
        &mock.url,
        &[
            "call",
            "lanes.get",
            "{\"workspace\":\"w-b\",\"label\":\"x\"}",
        ],
        &[("CARBON_CONFIG", cfg.as_str())],
    )
    .await;
    assert!(
        r.stderr
            .contains("workspace w-b is out of reach of profile `default`"),
        "{}",
        r.stderr
    );
}

#[tokio::test]
async fn the_workspace_can_come_from_the_environment() {
    let mock = echo_server().await;
    let r = carbon(
        &mock.url,
        &["lane", "get", "x"],
        &[("CARBON_WORKSPACE", "env-ws")],
    )
    .await;
    assert_eq!(r.code, 0, "{}", r.stderr);
    assert_eq!(mock.tool_calls()[0].1["workspace"], "env-ws");
}

#[tokio::test]
async fn no_workspace_is_refused_before_any_request() {
    let mock = echo_server().await;
    let r = carbon(&mock.url, &["lane", "get", "x"], &[]).await;
    assert_eq!(r.code, 1);
    assert!(r.stderr.contains("no workspace"), "{}", r.stderr);
    assert!(mock.requests().is_empty());
}

#[tokio::test]
async fn call_refuses_a_conflicting_workspace() {
    let mock = echo_server().await;
    let r = carbon(
        &mock.url,
        &["-w", "a", "call", "trees.get", "{\"workspace\":\"b\"}"],
        &[],
    )
    .await;
    assert_eq!(r.code, 1);
    assert!(
        r.stderr.contains(
            "--workspace names workspace a, but the arguments name workspace b; name one workspace, or the same in both"
        ),
        "{}",
        r.stderr
    );
    assert!(mock.requests().is_empty());
    let r = carbon(
        &mock.url,
        &["call", "trees.get", "{\"workspace\":\"b\"}"],
        &[("CARBON_WORKSPACE", "a")],
    )
    .await;
    assert_eq!(r.code, 1);
    assert!(
        r.stderr.contains(
            "CARBON_WORKSPACE names workspace a, but the arguments name workspace b; name one workspace, or the same in both"
        ),
        "{}",
        r.stderr
    );
    assert!(mock.requests().is_empty());
}

/// zaru ITEM-955: the workspace the arguments name is enough; the profile's
/// gives way to it, and an explicit one that agrees is kept.
#[tokio::test]
async fn call_acts_in_the_workspace_its_arguments_name_over_the_profiles() {
    let mock = echo_server().await;
    let (_tmp, cfg) = config_with("workspace = \"w-profile\"\n");
    let env = [("CARBON_CONFIG", cfg.as_str())];
    let r = carbon(
        &mock.url,
        &[
            "call",
            "trees.get",
            "{\"workspace\":\"b\",\"path_or_id\":\"x\"}",
        ],
        &env,
    )
    .await;
    assert_eq!(r.code, 0, "{}", r.stderr);
    let r = carbon(
        &mock.url,
        &[
            "-w",
            "b",
            "call",
            "trees.get",
            "{\"workspace\":\"b\",\"path_or_id\":\"x\"}",
        ],
        &env,
    )
    .await;
    assert_eq!(r.code, 0, "{}", r.stderr);
    let r = carbon(
        &mock.url,
        &["call", "trees.get", "{\"path_or_id\":\"x\"}"],
        &env,
    )
    .await;
    assert_eq!(r.code, 0, "{}", r.stderr);
    let calls = mock.tool_calls();
    assert_eq!(calls.len(), 3);
    assert_eq!(calls[0].1["workspace"], "b");
    assert_eq!(calls[1].1["workspace"], "b");
    assert_eq!(calls[2].1["workspace"], "w-profile");
}

/// zaru ITEM-955: a tool whose schema declares no `workspace` (tokens.spawn,
/// workspaces.update_grounding) gets exactly the arguments given, with or
/// without a workspace known.
#[tokio::test]
async fn call_sends_its_arguments_as_given_to_a_tool_that_declares_no_workspace() {
    let mock = Mock::builder()
        .tools(&["tokens.spawn", "trees.get"])
        .schema(
            "tokens.spawn",
            json!({"type": "object", "additionalProperties": false, "properties": {
                "session_label": {"type": "string"},
                "lifetime_seconds": {"type": "integer"}
            }}),
        )
        .schema("trees.get", scoped_schema(&["path_or_id"]))
        .start(|_, _| echo())
        .await;
    let given = "{\"session_label\":\"w-1\",\"lifetime_seconds\":600}";
    let with_w = carbon(
        &mock.url,
        &["-w", "ws-9", "call", "tokens.spawn", given],
        &[],
    )
    .await;
    assert_eq!(with_w.code, 0, "{}", with_w.stderr);
    let without = carbon(&mock.url, &["call", "tokens.spawn", given], &[]).await;
    assert_eq!(without.code, 0, "{}", without.stderr);
    let sent = json!({"session_label": "w-1", "lifetime_seconds": 600});
    let calls = mock.tool_calls();
    assert_eq!(calls.len(), 2);
    assert_eq!(calls[0].1, sent);
    assert_eq!(calls[1].1, sent);
    // A tool that declares `workspace`, with none known, is still refused
    // before it is called.
    let r = carbon(
        &mock.url,
        &["call", "trees.get", "{\"path_or_id\":\"x\"}"],
        &[],
    )
    .await;
    assert_eq!(r.code, 1);
    assert!(r.stderr.contains("no workspace"), "{}", r.stderr);
    assert_eq!(mock.tool_calls().len(), 2);
    // --instance reaches a tool that declares it.
    let r = carbon(
        &mock.url,
        &[
            "-w",
            "ws-9",
            "--instance",
            "main",
            "call",
            "trees.get",
            "{\"path_or_id\":\"x\"}",
        ],
        &[],
    )
    .await;
    assert_eq!(r.code, 0, "{}", r.stderr);
    assert_eq!(
        mock.tool_calls()[2].1,
        json!({"path_or_id": "x", "workspace": "ws-9", "instance": "main"})
    );
}

#[tokio::test]
async fn debug_output_redacts_the_token() {
    let mock = echo_server().await;
    let r = carbon(&mock.url, &["-w", "ws", "--debug", "lane", "get", "x"], &[]).await;
    assert_eq!(r.code, 0, "{}", r.stderr);
    assert!(
        r.stderr.contains("authorization: Bearer <redacted>"),
        "{}",
        r.stderr
    );
    assert!(!r.stderr.contains(TOKEN));
    assert!(!r.stdout.contains(TOKEN));
}

#[tokio::test]
async fn a_refused_token_never_echoes_it_and_hints_at_login() {
    let mock = echo_server().await;
    let r = carbon(
        &mock.url,
        &["-w", "ws", "lane", "get", "x"],
        &[("CARBON_TOKEN", "bad_token_xyz")],
    )
    .await;
    assert_eq!(r.code, 1);
    assert!(r.stderr.contains("HTTP 401"), "{}", r.stderr);
    assert!(r.stderr.contains("carbon auth login"));
    assert!(!r.stderr.contains("bad_token_xyz"));
}

#[tokio::test]
async fn token_stdin_is_read_and_never_printed() {
    let mock = echo_server().await;
    let url = mock.url.clone();
    let r = tokio::task::spawn_blocking(move || {
        use std::io::Write;
        let mut child = Command::new(env!("CARGO_BIN_EXE_carbon"))
            .args(["-w", "ws", "--token-stdin", "--debug", "lane", "get", "x"])
            .env("CARBON_SERVER", &url)
            .env_remove("CARBON_TOKEN")
            .env("CARBON_KEYRING", "off")
            .env("CARBON_CONFIG", "/nonexistent/carbon/config.toml")
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(format!("{TOKEN}\n").as_bytes())
            .unwrap();
        child.wait_with_output().unwrap()
    })
    .await
    .unwrap();
    let stderr = String::from_utf8_lossy(&r.stderr);
    assert!(r.status.success(), "{stderr}");
    assert!(!stderr.contains(TOKEN));
    assert!(!String::from_utf8_lossy(&r.stdout).contains(TOKEN));
}

#[tokio::test]
async fn patch_builds_operations_in_order() {
    let mock = echo_server().await;
    let tmp = tempfile::tempdir().unwrap();
    let text = tmp.path().join("b.txt");
    std::fs::write(&text, "new contents\n").unwrap();
    let upsert = format!("docs/b.txt=@{}", text.display());
    let r = carbon(
        &mock.url,
        &[
            "-w",
            "ws",
            "--tree",
            "repos/x",
            "patch",
            "--lane",
            "cli/initial",
            "--intent",
            "feat: why",
            "--remove",
            "old.txt",
            "--upsert",
            &upsert,
            "--mode",
            "docs/b.txt=100755",
            "--move",
            "a.rs=src/a.rs",
            "--expect",
            "old.txt=absent",
            "--expect",
            "docs/b.txt=absent",
            "--expect",
            "a.rs=absent",
            "--replace",
            "src/lib.rs",
            "--old",
            "fn x",
            "--new",
            "fn y",
            "--dry-run",
            "--expected-revision",
            "7",
            "--json",
        ],
        &[],
    )
    .await;
    assert_eq!(r.code, 0, "{}", r.stderr);
    let calls = mock.tool_calls();
    assert_eq!(calls.len(), 1);
    let (tool, args) = &calls[0];
    assert_eq!(tool, "trees.apply_patch");
    assert_eq!(args["path"], "repos/x");
    assert_eq!(args["lane"], "cli/initial");
    assert_eq!(args["intent"], "feat: why");
    assert_eq!(args["dry_run"], true);
    assert_eq!(args["expected_revision_id"], 7);
    assert_eq!(args["workspace"], "ws");
    assert_eq!(
        args["operations"],
        json!([
            {"op": "remove", "entry_path": "old.txt"},
            {"op": "upsert", "entry_path": "docs/b.txt", "content_text": "new contents\n", "mode": "100755"},
            {"op": "move", "entry_path": "a.rs", "to_path": "src/a.rs"},
            {"op": "patch", "entry_path": "src/lib.rs", "old_string": "fn x", "new_string": "fn y"}
        ])
    );
    let out: Value = serde_json::from_str(&r.stdout).unwrap();
    assert_eq!(out["tool"], "trees.apply_patch");
}

/// A materialized copy names what it read (ADR-0006 D2, D3): the upload
/// carries `expected_entries`, and the marker records what was written.
#[tokio::test]
async fn patch_sends_expected_hashes_from_the_materialize_marker() {
    let old = "aa".repeat(32);
    let new = "cc".repeat(32);
    let reply_sha = new.clone();
    let mock = Mock::builder()
        .tools(CARBON_TOOLS)
        .schema(
            "trees.apply_patch",
            json!({"type": "object", "properties": {"expected_entries": {"type": "object"}}}),
        )
        .start(move |_, _| {
            handler(move |name, args| {
                Reply::Json(json!({"tool": name, "arguments": args,
                    "results": [{"index": 0, "op": "upsert", "sha256": reply_sha}]}))
            })
        })
        .await;
    let tmp = tempfile::tempdir().unwrap();
    let marker = carbon_scm_cli_marker(&old);
    std::fs::create_dir_all(tmp.path().join(".carbon")).unwrap();
    std::fs::write(tmp.path().join(".carbon/materialized.json"), marker).unwrap();
    std::fs::create_dir_all(tmp.path().join("src")).unwrap();
    let file = tmp.path().join("src/a.rs");
    std::fs::write(&file, "fn a() {}\n").unwrap();
    let up_a = format!("src/a.rs=@{}", file.display());
    let up_new = format!("src/new.rs=@{}", file.display());
    let run = |extra: Vec<String>| {
        let mut args: Vec<String> = [
            "-w",
            "ws",
            "-t",
            "repos/x",
            "patch",
            "--lane",
            "l",
            "--intent",
            "i",
            "--replaces",
            "rewrite",
            "--upsert",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        args.push(up_a.clone());
        args.extend(extra);
        args
    };

    let args = run(vec!["--upsert".into(), up_new.clone()]);
    let argv: Vec<&str> = args.iter().map(String::as_str).collect();
    let r = carbon(&mock.url, &argv, &[]).await;
    assert_eq!(r.code, 0, "{}", r.stderr);
    let (_, sent) = &mock.tool_calls()[0];
    assert_eq!(
        sent["expected_entries"],
        json!({"src/a.rs": old, "src/new.rs": null})
    );
    let after: Value = serde_json::from_str(
        &std::fs::read_to_string(tmp.path().join(".carbon/materialized.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(
        after["entries"]["src/a.rs"], new,
        "the marker records the write"
    );

    // --expect overrides the marker.
    let explicit = format!("src/a.rs={}", "bb".repeat(32));
    let args = run(vec!["--expect".into(), explicit]);
    let argv: Vec<&str> = args.iter().map(String::as_str).collect();
    let r = carbon(&mock.url, &argv, &[]).await;
    assert_eq!(r.code, 0, "{}", r.stderr);
    assert_eq!(
        mock.tool_calls()[1].1["expected_entries"]["src/a.rs"],
        "bb".repeat(32)
    );

    // The marker's folder is never uploaded.
    let bad = format!(".carbon/materialized.json=@{}", file.display());
    let r = carbon(
        &mock.url,
        &[
            "-w", "ws", "-t", "repos/x", "patch", "--lane", "l", "--intent", "i", "--upsert", &bad,
        ],
        &[],
    )
    .await;
    assert_ne!(r.code, 0);
    assert!(r.stderr.contains("never uploaded"), "{}", r.stderr);
}

/// zaru ITEM-914: a tree's own `.carbon/` content, such as the Carbon
/// pipeline files at `.carbon/pipelines/*.yaml`, uploads like any other
/// file. Only the materialize marker's exact path is never uploaded.
#[tokio::test]
async fn patch_uploads_pipeline_files_under_carbon_but_never_the_marker() {
    let mock = Mock::builder()
        .tools(CARBON_TOOLS)
        .start(|_, _| {
            handler(|name, args| {
                Reply::Json(json!({"tool": name, "arguments": args,
                    "results": [{"index": 0, "op": "upsert", "sha256": "cc".repeat(32)}]}))
            })
        })
        .await;
    let tmp = tempfile::tempdir().unwrap();
    let file = tmp.path().join("ci.yaml");
    std::fs::write(&file, "on: push\n").unwrap();
    let up = format!(".carbon/pipelines/ci.yaml=@{}", file.display());
    let r = carbon(
        &mock.url,
        &[
            "-w",
            "ws",
            "-t",
            "repos/x",
            "patch",
            "--lane",
            "pipes",
            "--intent",
            "i",
            "--upsert",
            &up,
            "--expect",
            ".carbon/pipelines/ci.yaml=absent",
        ],
        &[],
    )
    .await;
    assert_eq!(r.code, 0, "{}", r.stderr);
    let calls = mock.tool_calls();
    assert_eq!(calls.len(), 1);
    let (tool, sent) = &calls[0];
    assert_eq!(tool, "trees.apply_patch");
    assert_eq!(sent["lane"], "pipes");
    assert_eq!(
        sent["operations"][0]["entry_path"],
        ".carbon/pipelines/ci.yaml"
    );

    // The marker itself is still never uploaded, as an upsert or as a move's target.
    let bad = format!(".carbon/materialized.json=@{}", file.display());
    let r = carbon(
        &mock.url,
        &[
            "-w", "ws", "-t", "repos/x", "patch", "--lane", "pipes", "--intent", "i", "--upsert",
            &bad,
        ],
        &[],
    )
    .await;
    assert_ne!(r.code, 0);
    assert!(r.stderr.contains("never uploaded"), "{}", r.stderr);
    assert_eq!(mock.tool_calls().len(), 1, "nothing was sent");
}

/// A submodule link (mode 160000) referencing another tree at a cut
/// (ADR-0197 O3) is one `--submodule <path>=tree:<ws>/<tree>@<cut>`
/// operation, guarded like every whole-entry write: the materialize marker
/// records the link it read, so the patch names it in `expected_entries`
/// (null, which is what the server's view holds for a link), and records the
/// new reference once the server accepts it.
#[tokio::test]
async fn patch_writes_a_submodule_link_guarded_by_the_marker() {
    let mock = Mock::builder()
        .tools(CARBON_TOOLS)
        .schema(
            "trees.apply_patch",
            json!({"type": "object", "properties": {"expected_entries": {"type": "object"}}}),
        )
        .start(move |_, _| {
            handler(move |name, args| {
                Reply::Json(json!({"tool": name, "arguments": args,
                    "results": [{"index": 0, "op": "upsert", "sha256": null},
                                {"index": 1, "op": "upsert", "sha256": null}]}))
            })
        })
        .await;
    let tmp = tempfile::tempdir().unwrap();
    let old_ref = "tree:aegis-architecture/repos/aegis-proto@migrate-1-aegis-proto";
    let new_ref = "tree:aegis-architecture/repos/aegis-proto@v2";
    let marker = json!({
        "format": "carbon-materialized/1",
        "workspace": "ws",
        "tree": "repos/x",
        "tree_id": null,
        "lane": null,
        "revision_id": 3,
        "snapshot": null,
        "partial": false,
        "path_prefix": null,
        "entries": {"src/a.rs": "aa".repeat(32)},
        "submodules": {"vendor/aegis-proto": {
            "commit": "0123456789abcdef0123456789abcdef01234567", "ref": old_ref}}
    });
    std::fs::create_dir_all(tmp.path().join(".carbon")).unwrap();
    std::fs::write(
        tmp.path().join(".carbon/materialized.json"),
        marker.to_string(),
    )
    .unwrap();
    let repoint = format!("vendor/aegis-proto={new_ref}");
    let added = format!("vendor/other={new_ref}");
    let tmp_path = tmp.path().to_path_buf();
    let url = mock.url.clone();
    let r = tokio::task::spawn_blocking(move || {
        Command::new(env!("CARGO_BIN_EXE_carbon"))
            .current_dir(&tmp_path)
            .args([
                "-w",
                "ws",
                "-t",
                "repos/x",
                "patch",
                "--lane",
                "l",
                "--intent",
                "i",
                "--submodule",
                &repoint,
                "--submodule",
                &added,
            ])
            .env_remove("CARBON_WORKSPACE")
            .env_remove("CARBON_TREE")
            .env_remove("CARBON_INSTANCE")
            .env("CARBON_SERVER", &url)
            .env("CARBON_TOKEN", TOKEN)
            .env("CARBON_KEYRING", "off")
            .env("CARBON_CONFIG", tmp_path.join("no-config.toml"))
            .env("CARBON_CACHE_DIR", fresh_cache_dir())
            .output()
            .unwrap()
    })
    .await
    .unwrap();
    let stderr = String::from_utf8_lossy(&r.stderr);
    assert!(r.status.success(), "{stderr}");
    assert!(
        !stderr.contains("not checked for a stale copy"),
        "the marker covers both paths: {stderr}"
    );
    let (tool, sent) = &mock.tool_calls()[0];
    assert_eq!(tool, "trees.apply_patch");
    assert_eq!(
        sent["operations"],
        json!([
            {"op": "upsert", "entry_path": "vendor/aegis-proto", "mode": "160000", "ref": new_ref},
            {"op": "upsert", "entry_path": "vendor/other", "mode": "160000", "ref": new_ref}
        ])
    );
    assert_eq!(
        sent["expected_entries"],
        json!({"vendor/aegis-proto": null, "vendor/other": null})
    );
    let after: Value = serde_json::from_str(
        &std::fs::read_to_string(tmp.path().join(".carbon/materialized.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(
        after["submodules"]["vendor/aegis-proto"]["ref"], new_ref,
        "the marker keeps the reference the patch wrote"
    );
    assert_eq!(after["submodules"]["vendor/other"]["ref"], new_ref);
    assert_eq!(after["entries"]["src/a.rs"], "aa".repeat(32));
}

/// A `--submodule` whose reference is not `tree:<workspace>/<tree>@<cut>`
/// is refused before any call.
#[tokio::test]
async fn patch_refuses_a_malformed_submodule_reference() {
    let mock = echo_server().await;
    for bad in [
        "vendor/x",
        "=tree:ws/repos/y@v1",
        "vendor/x=0123456789abcdef0123456789abcdef01234567",
        "vendor/x=tree:ws@v1",
        "vendor/x=tree:ws/repos/y",
        "vendor/x=tree:ws/repos/y@",
        "vendor/x=tree:/repos/y@v1",
    ] {
        let r = carbon(
            &mock.url,
            &[
                "-w",
                "ws",
                "-t",
                "repos/x",
                "patch",
                "--lane",
                "l",
                "--intent",
                "i",
                "--submodule",
                bad,
            ],
            &[],
        )
        .await;
        assert_ne!(r.code, 0, "{bad} was accepted");
        assert!(
            r.stderr
                .contains("--submodule takes <entry_path>=tree:<workspace>/<tree>@<cut>"),
            "{bad}: {}",
            r.stderr
        );
    }
    assert!(mock.tool_calls().is_empty());
}

/// Carbon Forge ADR-0235 D1 (zaru ITEM-900): a whole-entry operation with no
/// seen base (no marker covers the file, no --base, no --expect) is refused
/// before anything is sent, with the sentence naming how to supply one.
#[tokio::test]
async fn patch_refuses_a_whole_entry_write_with_no_seen_base() {
    let mock = echo_server().await;
    let tmp = tempfile::tempdir().unwrap();
    let file = tmp.path().join("a.rs");
    std::fs::write(&file, "x\n").unwrap();
    let up = format!("src/a.rs=@{}", file.display());
    for extra in [
        vec!["--upsert", up.as_str()],
        vec!["--remove", "src/b.rs"],
        vec!["--move", "src/c.rs=src/d.rs", "--upsert", up.as_str()],
    ] {
        let mut argv = vec![
            "-w", "ws", "-t", "repos/x", "patch", "--lane", "l", "--intent", "i",
        ];
        argv.extend(extra.iter().copied());
        let r = carbon(&mock.url, &argv, &[]).await;
        assert_ne!(r.code, 0, "{argv:?} was sent");
        assert!(
            r.stderr.contains("a patch names what each entry it replaces, removes or moves held when you read it. Send it from a copy `carbon materialize` wrote (without --no-marker), or pass --base <revision> with the trunk revision you read, or --expect PATH=SHA256|absent"),
            "{}",
            r.stderr
        );
    }
    let r = carbon(
        &mock.url,
        &[
            "-w",
            "ws",
            "-t",
            "repos/x",
            "patch",
            "--lane",
            "l",
            "--intent",
            "i",
            "--move",
            "src/c.rs=src/d.rs",
            "--upsert",
            &up,
        ],
        &[],
    )
    .await;
    assert!(
        r.stderr.contains("no base for src/a.rs, src/c.rs:"),
        "{}",
        r.stderr
    );
    assert!(mock.tool_calls().is_empty(), "nothing is sent");
    // --overwrite is gone: there is no upload without a seen base.
    let r = carbon(
        &mock.url,
        &[
            "-w",
            "ws",
            "-t",
            "repos/x",
            "patch",
            "--lane",
            "l",
            "--intent",
            "i",
            "--upsert",
            &up,
            "--overwrite",
        ],
        &[],
    )
    .await;
    assert_ne!(r.code, 0);
    assert!(mock.tool_calls().is_empty());
    // A substitution carries its own base and needs none.
    let r = carbon(
        &mock.url,
        &[
            "-w",
            "ws",
            "-t",
            "repos/x",
            "patch",
            "--lane",
            "l",
            "--intent",
            "i",
            "--replace",
            "src/a.rs",
            "--old",
            "x",
            "--new",
            "y",
        ],
        &[],
    )
    .await;
    assert_eq!(r.code, 0, "{}", r.stderr);
    assert!(mock.tool_calls()[0].1.get("expected_entries").is_none());
}

/// `--base <revision>` names, for each whole entry, what the trunk held at
/// that revision (trees.get at revision_id, filtered to the exact path): a
/// hash, or null for an absent entry or a link. It overrides the marker, and
/// `--expect` overrides it.
#[tokio::test]
async fn patch_names_the_base_revision_it_was_given() {
    let held = "dd".repeat(32);
    let link = "ee".repeat(32);
    let reply_held = held.clone();
    let reply_link = link.clone();
    let mock = Mock::builder()
        .tools(CARBON_TOOLS)
        .start(move |_, _| {
            let held = reply_held.clone();
            let link = reply_link.clone();
            handler(move |name, args| {
                if name == "trees.get" {
                    let prefix = args["path_prefix"].as_str().unwrap_or_default().to_string();
                    let entries = match prefix.as_str() {
                        "src/a.rs" => json!([
                            {"path": "src/a.rs", "mode": "100644", "sha256": held},
                            {"path": "src/a.rs.orig", "mode": "100644", "sha256": "ff".repeat(32)}
                        ]),
                        "vendor/proto" => json!([
                            {"path": "vendor/proto", "mode": "160000", "commit": link}
                        ]),
                        _ => json!([]),
                    };
                    return Reply::Json(
                        json!({"path": "repos/x", "revision_id": 7, "entries": entries}),
                    );
                }
                Reply::Json(json!({"tool": name, "arguments": args, "results": []}))
            })
        })
        .await;
    let tmp = tempfile::tempdir().unwrap();
    // A marker that says otherwise: --base overrides it.
    std::fs::create_dir_all(tmp.path().join(".carbon")).unwrap();
    std::fs::write(
        tmp.path().join(".carbon/materialized.json"),
        carbon_scm_cli_marker(&"aa".repeat(32)),
    )
    .unwrap();
    std::fs::create_dir_all(tmp.path().join("src")).unwrap();
    let file = tmp.path().join("src/a.rs");
    std::fs::write(&file, "x\n").unwrap();
    let up = format!("src/a.rs=@{}", file.display());
    let new_up = format!("src/new.rs=@{}", file.display());
    let expect = format!("src/gone.rs={}", "bb".repeat(32));
    let r = carbon(
        &mock.url,
        &[
            "-w",
            "ws",
            "-t",
            "repos/x",
            "patch",
            "--lane",
            "l",
            "--intent",
            "i",
            "--replaces",
            "rewrite",
            "--upsert",
            &up,
            "--upsert",
            &new_up,
            "--remove",
            "vendor/proto",
            "--remove",
            "src/gone.rs",
            "--expect",
            &expect,
            "--base",
            "7",
        ],
        &[],
    )
    .await;
    assert_eq!(r.code, 0, "{}", r.stderr);
    let calls = mock.tool_calls();
    let reads: Vec<&Value> = calls
        .iter()
        .filter(|(t, _)| t == "trees.get")
        .map(|(_, a)| a)
        .collect();
    assert_eq!(reads.len(), 3, "one read per path --expect does not name");
    assert!(
        reads
            .iter()
            .all(|a| a["revision_id"] == 7 && a["path_or_id"] == "repos/x")
    );
    let (tool, sent) = calls.last().unwrap();
    assert_eq!(tool, "trees.apply_patch");
    assert_eq!(
        sent["expected_entries"],
        json!({"src/a.rs": held, "src/new.rs": null, "vendor/proto": null, "src/gone.rs": "bb".repeat(32)})
    );
}

fn carbon_scm_cli_marker(sha: &str) -> String {
    json!({
        "format": "carbon-materialized/1",
        "workspace": "ws",
        "tree": "repos/x",
        "tree_id": null,
        "lane": null,
        "revision_id": 3,
        "snapshot": null,
        "partial": false,
        "path_prefix": null,
        "entries": {"src/a.rs": sha}
    })
    .to_string()
}

/// carbon-scm ADR-0017 D6 (ITEM-27): an upsert of an entry the marker holds
/// as text replaces that file's whole text. Without `--replaces` it is
/// refused before any call, naming the operation, the entry and the way to
/// edit in place. A new entry is no replacement. `--replaces` with nothing
/// it replaces is refused, and so is a reason D2 does not name.
#[tokio::test]
async fn patch_refuses_replacing_a_text_file_without_saying_why() {
    let held = "aa".repeat(32);
    let mock = Mock::builder()
        .tools(CARBON_TOOLS)
        .schema(
            "trees.apply_patch",
            json!({"type": "object", "properties": {
                "expected_entries": {"type": "object"},
                "operations": {"type": "array", "items": {"type": "object", "properties": {
                    "op": {"type": "string"},
                    "replaces": {"type": "string", "enum": ["generated", "vendored", "rewrite"]}
                }}}
            }}),
        )
        .start(move |_, _| {
            handler(move |name, args| {
                Reply::Json(json!({"tool": name, "arguments": args,
                    "results": [{"index": 0, "op": "upsert", "sha256": "cc".repeat(32)}]}))
            })
        })
        .await;
    let tmp = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(tmp.path().join(".carbon")).unwrap();
    std::fs::write(
        tmp.path().join(".carbon/materialized.json"),
        carbon_scm_cli_marker(&held),
    )
    .unwrap();
    std::fs::create_dir_all(tmp.path().join("src")).unwrap();
    let file = tmp.path().join("src/a.rs");
    std::fs::write(&file, "fn a() {}\n").unwrap();
    let held_up = format!("src/a.rs=@{}", file.display());
    let new_up = format!("src/new.rs=@{}", file.display());
    let other_up = format!("src/other.rs=@{}", file.display());
    let run = |extra: &[&str]| -> Vec<String> {
        [
            "-w", "ws", "-t", "repos/x", "patch", "--lane", "l", "--intent", "i",
        ]
        .iter()
        .chain(extra.iter())
        .map(|s| s.to_string())
        .collect()
    };

    let args = run(&["--upsert", &held_up]);
    let argv: Vec<&str> = args.iter().map(String::as_str).collect();
    let r = carbon(&mock.url, &argv, &[]).await;
    assert_ne!(r.code, 0, "a replacement with no reason was sent");
    assert!(
        r.stderr.contains("operations[0] (upsert) replaces the whole text of src/a.rs; change it with op patch (old_string, new_string), or say why it is replaced whole with --replaces (generated, vendored or rewrite)."),
        "{}",
        r.stderr
    );
    assert!(
        r.stderr
            .contains("carbon patch --replace PATH --old OLD --new NEW edits a file in place."),
        "{}",
        r.stderr
    );
    assert!(mock.tool_calls().is_empty(), "nothing is sent");

    // A new entry is created, not replaced, and needs no reason.
    let args = run(&["--upsert", &new_up]);
    let argv: Vec<&str> = args.iter().map(String::as_str).collect();
    let r = carbon(&mock.url, &argv, &[]).await;
    assert_eq!(r.code, 0, "{}", r.stderr);
    assert!(
        mock.tool_calls()[0].1["operations"][0]
            .get("replaces")
            .is_none()
    );

    // With a reason, it goes on the operation the server declares it for.
    let args = run(&["--upsert", &held_up, "--replaces", "generated"]);
    let argv: Vec<&str> = args.iter().map(String::as_str).collect();
    let r = carbon(&mock.url, &argv, &[]).await;
    assert_eq!(r.code, 0, "{}", r.stderr);
    assert_eq!(
        mock.tool_calls()[1].1["operations"][0]["replaces"],
        "generated"
    );

    // --replaces with nothing it replaces is refused before any call.
    let args = run(&["--upsert", &other_up, "--replaces", "rewrite"]);
    let argv: Vec<&str> = args.iter().map(String::as_str).collect();
    let r = carbon(&mock.url, &argv, &[]).await;
    assert_ne!(r.code, 0);
    assert!(
        r.stderr.contains("--replaces applies only to an --upsert that replaces an existing text file; src/other.rs is created"),
        "{}",
        r.stderr
    );
    assert_eq!(mock.tool_calls().len(), 2, "nothing more is sent");

    // A reason D2 does not name is a usage error.
    let args = run(&["--upsert", &held_up, "--replaces", "because"]);
    let argv: Vec<&str> = args.iter().map(String::as_str).collect();
    let r = carbon(&mock.url, &argv, &[]).await;
    assert_eq!(r.code, 2, "{}", r.stderr);
}

/// ADR-0017 D6 and D7: a server that does not declare `replaces` (Carbon MCP
/// API 4.0.0) is never sent it, but the CLI still asks for the reason.
#[tokio::test]
async fn patch_sends_no_replaces_to_a_server_that_does_not_declare_it() {
    let held = "aa".repeat(32);
    let mock = Mock::builder()
        .tools(CARBON_TOOLS)
        .schema(
            "trees.apply_patch",
            json!({"type": "object", "properties": {"expected_entries": {"type": "object"}}}),
        )
        .start(move |_, _| {
            handler(move |name, args| {
                Reply::Json(json!({"tool": name, "arguments": args,
                    "results": [{"index": 0, "op": "upsert", "sha256": "cc".repeat(32)}]}))
            })
        })
        .await;
    let tmp = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(tmp.path().join(".carbon")).unwrap();
    std::fs::write(
        tmp.path().join(".carbon/materialized.json"),
        carbon_scm_cli_marker(&held),
    )
    .unwrap();
    std::fs::create_dir_all(tmp.path().join("src")).unwrap();
    let file = tmp.path().join("src/a.rs");
    std::fs::write(&file, "fn a() {}\n").unwrap();
    let up = format!("src/a.rs=@{}", file.display());
    let base = [
        "-w", "ws", "-t", "repos/x", "patch", "--lane", "l", "--intent", "i", "--upsert", &up,
    ];
    let r = carbon(&mock.url, &base, &[]).await;
    assert_ne!(r.code, 0);
    assert!(mock.tool_calls().is_empty());
    let mut argv = base.to_vec();
    argv.extend(["--replaces", "vendored"]);
    let r = carbon(&mock.url, &argv, &[]).await;
    assert_eq!(r.code, 0, "{}", r.stderr);
    let (_, sent) = &mock.tool_calls()[0];
    assert!(sent["operations"][0].get("replaces").is_none(), "{sent}");
    assert_eq!(sent["expected_entries"]["src/a.rs"], held);
}

#[tokio::test]
async fn patch_stores_binary_content_as_a_blob_first() {
    let mock = echo_server().await;
    let tmp = tempfile::tempdir().unwrap();
    let bin = tmp.path().join("logo.png");
    std::fs::write(&bin, [0x89u8, 0x50, 0x4e, 0x47, 0xff, 0x00]).unwrap();
    let upsert = format!("logo.png=@{}", bin.display());
    let mock_url = mock.url.clone();
    let r = carbon(
        &mock_url,
        &[
            "-w", "ws", "-t", "repos/x", "patch", "--lane", "l", "--intent", "i", "--upsert",
            &upsert,
        ],
        &[],
    )
    .await;
    // The echo server answers blobs.put without a sha256, which the CLI refuses.
    assert_eq!(r.code, 1);
    assert!(
        r.stderr.contains("blobs.put answered no sha256"),
        "{}",
        r.stderr
    );
    let calls = mock.tool_calls();
    assert_eq!(calls[0].0, "blobs.put");
    assert!(calls[0].1["content_base64"].is_string());
}

#[tokio::test]
async fn patch_without_lane_or_intent_is_a_usage_error() {
    let mock = echo_server().await;
    let r = carbon(
        &mock.url,
        &[
            "-w", "ws", "-t", "x", "patch", "--intent", "i", "--remove", "a",
        ],
        &[],
    )
    .await;
    assert_eq!(r.code, 2);
    let r = carbon(
        &mock.url,
        &[
            "-w", "ws", "-t", "x", "patch", "--lane", "l", "--remove", "a",
        ],
        &[],
    )
    .await;
    assert_eq!(r.code, 2);
    assert!(mock.requests().is_empty());
}

#[tokio::test]
async fn tool_errors_exit_nonzero_with_json() {
    let mock = Mock::builder()
        .tools(CARBON_TOOLS)
        .start(|_, _| handler(|_, _| Reply::Error("Lane not found.".into())))
        .await;
    let r = carbon(&mock.url, &["-w", "ws", "--json", "lane", "get", "x"], &[]).await;
    assert_eq!(r.code, 1);
    let v: Value = serde_json::from_str(&r.stdout).unwrap();
    assert_eq!(v["error"], "lanes.get: Lane not found.");
}

#[tokio::test]
async fn version_prints_the_mcp_api() {
    let r = carbon("http://127.0.0.1:9/never", &["--version"], &[]).await;
    assert_eq!(r.code, 0);
    assert_eq!(
        r.stdout.trim(),
        format!(
            "carbon {} (Carbon MCP API {})",
            env!("CARGO_PKG_VERSION"),
            carbon_cli::mcp::MCP_API_VERSION
        )
    );
}

#[tokio::test]
async fn version_against_a_server() {
    // A newer MINOR of the API this carbon speaks.
    let major = carbon_cli::mcp::MCP_API_VERSION.split('.').next().unwrap();
    let newer = format!("{major}.999.0");
    let mock = Mock::builder()
        .tools(CARBON_TOOLS)
        .server_version(Some(&newer))
        .start(|_, _| echo())
        .await;
    let r = carbon("unused", &["version", "--server", &mock.url, "--json"], &[]).await;
    assert_eq!(r.code, 0, "{}", r.stderr);
    let v: Value = serde_json::from_str(&r.stdout).unwrap();
    assert_eq!(v["carbon"], env!("CARGO_PKG_VERSION"));
    assert_eq!(v["server"]["mcp_api"], newer.as_str());
    assert_eq!(v["server"]["compat"]["status"], "server_newer");
    assert!(
        r.stderr.contains(&format!(
            "`carbon upgrade` installs the newest carbon that speaks Carbon MCP API {major}.x"
        )),
        "{}",
        r.stderr
    );
}

/// carbon-scm ITEM-45, ADR-0009 U8: an extension learns the server's own
/// version, its `serverInfo.version` (Carbon Forge answers its own API
/// version there), from `carbon version --server --json`, apart from the
/// Carbon MCP API version the server implements.
#[tokio::test]
async fn version_against_a_server_names_the_servers_own_version() {
    let mock = Mock::builder()
        .tools(CARBON_TOOLS)
        .server_version(Some(carbon_cli::mcp::MCP_API_VERSION))
        .server_info_version(Some("1.2.3"))
        .start(|_, _| echo())
        .await;
    let r = carbon("unused", &["version", "--server", &mock.url, "--json"], &[]).await;
    assert_eq!(r.code, 0, "{}", r.stderr);
    let v: Value = serde_json::from_str(&r.stdout).unwrap();
    assert_eq!(v["server"]["version"], "1.2.3");
    assert_eq!(v["server"]["mcp_api"], carbon_cli::mcp::MCP_API_VERSION);

    let mock = Mock::builder()
        .tools(CARBON_TOOLS)
        .server_version(Some(carbon_cli::mcp::MCP_API_VERSION))
        .server_info_version(None)
        .start(|_, _| echo())
        .await;
    let r = carbon("unused", &["version", "--server", &mock.url, "--json"], &[]).await;
    assert_eq!(r.code, 0, "{}", r.stderr);
    let v: Value = serde_json::from_str(&r.stdout).unwrap();
    assert!(
        v["server"].get("version").is_some_and(Value::is_null),
        "a server that names no version of its own answers null: {v}"
    );
}

#[tokio::test]
async fn a_major_mismatch_refuses_unless_ignored() {
    let mock = Mock::builder()
        .tools(CARBON_TOOLS)
        .server_version(Some("99.0.0"))
        .start(|_, _| echo())
        .await;
    let r = carbon(&mock.url, &["-w", "ws", "lane", "get", "x"], &[]).await;
    assert_eq!(r.code, 1);
    assert!(r.stderr.contains("different major version"), "{}", r.stderr);
    assert!(mock.tool_calls().is_empty());
    let r = carbon(
        &mock.url,
        &["-w", "ws", "--ignore-version", "lane", "get", "x"],
        &[],
    )
    .await;
    assert_eq!(r.code, 0, "{}", r.stderr);
}

/// A command runs on a server of the other MAJOR this carbon accepts, and one
/// notice says that the versions differ (ADR-0004 D4, Update of 2026-12-29).
#[tokio::test]
async fn a_5_x_server_is_warned_of_and_served() {
    let mock = Mock::builder()
        .tools(CARBON_TOOLS)
        .server_version(Some("5.0.0"))
        .start(|_, _| echo())
        .await;
    let r = carbon(&mock.url, &["-w", "ws", "lane", "get", "x"], &[]).await;
    assert_eq!(r.code, 0, "{}", r.stderr);
    assert_eq!(mock.tool_calls().len(), 1);
    assert!(
        !r.stderr.contains("different major version"),
        "{}",
        r.stderr
    );
}

#[tokio::test]
async fn a_server_without_a_semver_warns_once_and_proceeds() {
    let mock = Mock::builder()
        .tools(CARBON_TOOLS)
        .server_version(Some("4be1c0de"))
        .start(|_, _| echo())
        .await;
    let r = carbon(&mock.url, &["-w", "ws", "lane", "get", "x"], &[]).await;
    assert_eq!(r.code, 0, "{}", r.stderr);
    assert_eq!(
        r.stderr
            .matches("does not advertise a Carbon MCP API version")
            .count(),
        1
    );
}

#[tokio::test]
async fn materialize_then_verify_offline() {
    let readme = b"# demo\n".to_vec();
    let sha = carbon_cli::seal::blob_hash(&readme);
    let entry =
        carbon_cli::seal::ManifestEntry::file("README.md", "100644", &sha, readme.len() as u64);
    let manifest = carbon_cli::seal::manifest_hash(std::slice::from_ref(&entry)).unwrap();
    let mock = Mock::builder()
        .tools(CARBON_TOOLS)
        .start(move |base, blobs| {
            let url = common::serve_blob_into(&blobs, &base, &sha, &readme);
            handler(move |_, _| {
                let mut e = serde_json::to_value(&entry).unwrap();
                e["url"] = json!(url);
                Reply::Json(json!({"tree_id": "t", "path": "repos/x", "manifest_sha256": manifest, "entries": [e], "next_offset": null}))
            })
        })
        .await;
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("out");
    let dir_s = dir.display().to_string();
    let r = carbon(
        &mock.url,
        &["-w", "ws", "-t", "repos/x", "materialize", &dir_s, "--json"],
        &[],
    )
    .await;
    assert_eq!(r.code, 0, "{}", r.stderr);
    let receipt = tmp.path().join("receipt.json");
    std::fs::write(&receipt, &r.stdout).unwrap();
    let receipt_s = receipt.display().to_string();

    let ok = carbon(
        "unused",
        &["seal", "verify", &dir_s, "--manifest-file", &receipt_s],
        &[],
    )
    .await;
    assert_eq!(ok.code, 0, "{}{}", ok.stdout, ok.stderr);
    assert!(ok.stdout.contains("valid"));

    std::fs::write(Path::new(&dir).join("README.md"), b"# tampered\n").unwrap();
    let bad = carbon(
        "unused",
        &[
            "seal",
            "verify",
            &dir_s,
            "--manifest-file",
            &receipt_s,
            "--json",
        ],
        &[],
    )
    .await;
    assert_eq!(bad.code, 3, "{}", bad.stdout);
    let v: Value = serde_json::from_str(&bad.stdout).unwrap();
    assert_eq!(v["valid"], false);
}

#[cfg(unix)]
#[tokio::test]
async fn seal_verify_checks_a_commit_against_a_directory() {
    // The tree of git-archive's nested-tree vector, materialized by hand.
    let tmp = tempfile::tempdir().unwrap();
    let d = tmp.path().join("tree");
    for p in ["a.b", "a0", "a-b", "a/x"] {
        let f = d.join(p);
        std::fs::create_dir_all(f.parent().unwrap()).unwrap();
        std::fs::write(f, b"hello\n").unwrap();
    }
    std::fs::write(d.join("B"), b"hello\n").unwrap();
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(d.join("B"), std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let scanned = carbon_cli::verify::scan_dir(&d).unwrap();
    let entries: Vec<_> = scanned.iter().map(|s| s.manifest_entry()).collect();
    let manifest = carbon_cli::seal::manifest_hash(&entries).unwrap();
    let commit = format!(
        "tree 4a98e4db8cbf031beb4efa03f2a1bf3daa7a0f99\nauthor u <u@x> 1 +0000\ncommitter Carbon Forge <archive@x> 1 +0000\n\nfeat: x\n\nCarbon-Changeset: c\nCarbon-Tree-Revision: 1\nCarbon-Seal: unsealed\nCarbon-Manifest: {manifest}\n"
    );
    let cfile = tmp.path().join("commit");
    std::fs::write(&cfile, &commit).unwrap();
    let d_s = d.display().to_string();
    let c_s = cfile.display().to_string();
    let r = carbon(
        "unused",
        &["seal", "verify", &d_s, "--commit", &c_s, "--json"],
        &[],
    )
    .await;
    assert_eq!(r.code, 0, "{}{}", r.stdout, r.stderr);
    let v: Value = serde_json::from_str(&r.stdout).unwrap();
    assert_eq!(v["valid"], true, "{v}");
    assert_eq!(
        v["computed"]["git_tree"],
        "4a98e4db8cbf031beb4efa03f2a1bf3daa7a0f99"
    );

    let bad = commit.replace(&manifest, &"0".repeat(64));
    std::fs::write(&cfile, bad).unwrap();
    let r = carbon("unused", &["seal", "verify", &d_s, "--commit", &c_s], &[]).await;
    assert_eq!(r.code, 3);
}

#[tokio::test]
async fn a_token_is_never_accepted_as_an_argument() {
    let r = carbon("unused", &["--token", "abc", "tools"], &[]).await;
    assert_eq!(r.code, 2);
}

#[tokio::test]
async fn the_config_refuses_a_token() {
    let tmp = tempfile::tempdir().unwrap();
    let cfg = tmp.path().join("config.toml");
    let cfg_s = cfg.display().to_string();
    let r = carbon(
        "unused",
        &["config", "set", "token", "abc"],
        &[("CARBON_CONFIG", &cfg_s)],
    )
    .await;
    assert_eq!(r.code, 1);
    assert!(!cfg.exists());
    let r = carbon(
        "unused",
        &["config", "set", "workspace", "w-1"],
        &[("CARBON_CONFIG", &cfg_s)],
    )
    .await;
    assert_eq!(r.code, 0, "{}", r.stderr);
    let mock = echo_server().await;
    let r = carbon(
        &mock.url,
        &["lane", "get", "x"],
        &[("CARBON_CONFIG", &cfg_s)],
    )
    .await;
    assert_eq!(r.code, 0, "{}", r.stderr);
    assert_eq!(mock.tool_calls()[0].1["workspace"], "w-1");
}

#[tokio::test]
async fn a_version_notice_is_shown_once_per_server_and_version() {
    let mock = Mock::builder()
        .tools(CARBON_TOOLS)
        .server_version(Some("4be1c0de"))
        .start(|_, _| echo())
        .await;
    let cache = fresh_cache_dir();
    let cache_s = cache.to_string_lossy().into_owned();
    let env = [("CARBON_CACHE_DIR", cache_s.as_str())];
    let first = carbon(&mock.url, &["-w", "ws", "lane", "get", "x"], &env).await;
    let second = carbon(&mock.url, &["-w", "ws", "lane", "get", "x"], &env).await;
    assert_eq!(second.code, 0, "{}", second.stderr);
    assert!(
        first.stderr.contains("does not advertise"),
        "{}",
        first.stderr
    );
    assert!(
        !second.stderr.contains("does not advertise"),
        "{}",
        second.stderr
    );
    let debug = carbon(
        &mock.url,
        &["-w", "ws", "--debug", "lane", "get", "x"],
        &env,
    )
    .await;
    assert!(
        debug.stderr.contains("does not advertise"),
        "--debug always shows it"
    );
}

#[tokio::test]
async fn exec_hands_the_token_to_the_child_only() {
    let mock = Mock::builder()
        .tools(CARBON_TOOLS)
        .start(|_, _| echo())
        .await;
    let r = carbon(
        &mock.url,
        &[
            "-w",
            "ws",
            "exec",
            "--",
            "sh",
            "-c",
            "test \"$CARBON_TOKEN\" = \"$EXPECT\" && echo \"ws=$CARBON_WORKSPACE\"; exit 7",
        ],
        &[("EXPECT", TOKEN)],
    )
    .await;
    assert_eq!(
        r.code, 7,
        "the child's exit code passes through: {}",
        r.stderr
    );
    assert!(r.stdout.contains("ws=ws"), "{}", r.stdout);
    assert!(!r.stdout.contains(TOKEN) && !r.stderr.contains(TOKEN));
}

// ------------------------------------------------------------ deploy watching

/// A deploy-status reply for `cut` whose run is `state` (in_progress, success, failure).
fn deploy_reply(cut: &str, state: &str) -> Value {
    let run = if state == "in_progress" {
        json!({"id": 7, "name": "deploy", "status": "in_progress"})
    } else {
        json!({"id": 7, "name": "deploy", "status": "completed", "conclusion": state,
               "html_url": "https://github.com/o/r/actions/runs/7"})
    };
    json!({"cut": cut, "commit_id": "ed62d2450a736ed282b5272af4b90739111b1c97",
           "remote": "https://github.com/o/r.git", "summary": state, "runs": [run]})
}

const FAST: [&str; 4] = ["--interval", "10ms", "--no-runs-grace", "200ms"];

/// The snapshot of the mock cuts below.
const SNAP: &str = "5b0c1f4e-7d1a-4c55-9f0e-2a7a3b1c9d11";

/// snapshots.materialize's page of a cut holding these trees.
fn cut_of(paths: &[&str]) -> Value {
    let entries: Vec<Value> = paths
        .iter()
        .map(|p| json!({"kind": "tree", "entity_id": p, "path": p, "status": "present"}))
        .collect();
    json!({"snapshot_id": SNAP, "entries": entries, "next_offset": null})
}

/// trees.get of a tree at a cut: an archive remote and no submodule link.
fn tree_with_remote() -> Value {
    json!({"archive_remote": {"host": "github", "remote": "https://github.com/o/r.git"},
           "entries": [{"path": "README.md", "mode": "100644"}], "next_offset": null})
}

/// Cut v8 (zaru ITEM-1305): repos/app, whose submodule link vendor/proto
/// pins repos/proto at the cut; repos/proto; repos/site, whose remote already
/// holds its render; and repos/notes, which has no archive remote. The
/// manifest lists repos/app first, so pushing in its order would push the app
/// before the commit it pins. Each push is recorded in `pushed`, and a tree's
/// push job reads done, its remote holding the render, once it is pushed.
fn cut_v8(pushed: std::sync::Arc<std::sync::Mutex<Vec<String>>>) -> common::Handler {
    let cut = ["repos/app", "repos/proto", "repos/site", "repos/notes"];
    handler(move |name, args| {
        let tree = args["tree"]
            .as_str()
            .or(args["path_or_id"].as_str())
            .unwrap_or("")
            .to_string();
        let commit = |t: &str| match t {
            "repos/app" => "a1".repeat(20),
            "repos/proto" => "b2".repeat(20),
            "repos/site" => "c3".repeat(20),
            _ => "d4".repeat(20),
        };
        match name {
            "snapshots.materialize" => Reply::Json(cut_of(&cut)),
            "trees.get" => {
                let remote = if tree == "repos/notes" {
                    Value::Null
                } else {
                    json!({"host": "github", "remote": "https://github.com/o/r.git"})
                };
                let mut entries = vec![json!({"path": "README.md", "mode": "100644"})];
                if tree == "repos/app" {
                    let pin = "tree:ws/repos/proto@v8";
                    let link = json!({"path": "vendor/proto", "mode": "160000", "ref": pin});
                    entries.push(link);
                }
                Reply::Json(json!({"archive_remote": remote, "entries": entries}))
            }
            "archives.render" => {
                Reply::Json(json!({"tree": tree, "commit_sha1": commit(&tree), "cut": args["cut"]}))
            }
            "archives.push" => {
                pushed.lock().unwrap().push(tree.clone());
                Reply::Json(json!({"job_id": "j-1", "queued": true}))
            }
            "archives.deploy_status" => {
                let done = pushed.lock().unwrap().contains(&tree);
                let sha = if tree == "repos/site" || done {
                    commit(&tree)
                } else {
                    "0f".repeat(20)
                };
                let job = json!({"id": "j-1", "state": "done", "pushed_sha": sha});
                Reply::Json(json!({"cut": args["cut"], "runs": [], "push_job": job}))
            }
            other => Reply::Error(format!("unexpected {other}")),
        }
    })
}

/// The pushes and push-job reads, in order, as "<tool> <tree>".
fn pushes_and_reads(calls: &[(String, Value)]) -> Vec<String> {
    calls
        .iter()
        .filter(|(t, _)| t == "archives.push" || t == "archives.deploy_status")
        .map(|(t, a)| format!("{t} {}", a["tree"].as_str().unwrap_or("")))
        .collect()
}

/// A cut that renders to a commit the remote already had starts no run: the
/// earlier push's runs are not reported as this push's deploy.
#[tokio::test]
async fn publish_wait_does_not_count_an_earlier_pushs_runs() {
    let mock = Mock::builder()
        .tools(CARBON_TOOLS)
        .start(move |_, _| {
            handler(move |name, args| match name {
                "snapshots.materialize" => Reply::Json(cut_of(&["repos/a"])),
                "trees.get" => Reply::Json(tree_with_remote()),
                "archives.render" => {
                    Reply::Json(json!({"commit_sha1": "ab".repeat(20), "cut": args["cut"]}))
                }
                "archives.push" => Reply::Json(json!({"job_id": "j-1", "queued": true})),
                "archives.deploy_status" => {
                    Reply::Json(deploy_reply(args["cut"].as_str().unwrap(), "success"))
                }
                other => Reply::Error(format!("unexpected {other}")),
            })
        })
        .await;
    let mut args = vec![
        "-w", "ws", "archive", "publish", "--cut", "v9", "--wait", "repos/a",
    ];
    args.extend(FAST);
    let r = carbon(&mock.url, &args, &[]).await;
    assert_eq!(r.code, 0, "{}\n{}", r.stdout, r.stderr);
    assert!(r.stderr.contains("was pushed before"), "{}", r.stderr);
    assert!(r.stdout.contains("nothing was deployed"), "{}", r.stdout);
    assert!(
        !r.stdout.contains("repos/a: deployed (cut v9"),
        "{}",
        r.stdout
    );
}

#[tokio::test]
async fn publish_renders_and_pushes_each_tree_then_follows_every_deploy() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let reads = std::sync::Arc::new(AtomicUsize::new(0));
    let r2 = reads.clone();
    let pushed = std::sync::Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let p2 = pushed.clone();
    let mock = Mock::builder()
        .tools(CARBON_TOOLS)
        .start(move |_, _| {
            let reads = r2.clone();
            let pushed = p2.clone();
            handler(move |name, args| match name {
                "snapshots.materialize" => Reply::Json(cut_of(&["repos/a", "repos/b"])),
                "trees.get" => Reply::Json(tree_with_remote()),
                "archives.render" => {
                    Reply::Json(json!({"commit_sha1": "ab".repeat(20), "cut": args["cut"]}))
                }
                "archives.push" => {
                    pushed
                        .lock()
                        .unwrap()
                        .push(args["tree"].as_str().unwrap().to_string());
                    Reply::Json(json!({"job_id": "j-1", "queued": true}))
                }
                "archives.deploy_status" => {
                    // A fresh commit has no runs until it is pushed.
                    if !pushed
                        .lock()
                        .unwrap()
                        .iter()
                        .any(|t| t == args["tree"].as_str().unwrap())
                    {
                        return Reply::Json(
                            json!({"cut": args["cut"], "runs": [], "summary": "waiting"}),
                        );
                    }
                    let n = reads.fetch_add(1, Ordering::SeqCst);
                    let state = if n < 2 { "in_progress" } else { "success" };
                    Reply::Json(deploy_reply(args["cut"].as_str().unwrap(), state))
                }
                other => Reply::Error(format!("unexpected {other}")),
            })
        })
        .await;
    let mut args = vec![
        "-w", "ws", "archive", "publish", "--cut", "v9", "--wait", "repos/a", "repos/b",
    ];
    args.extend(FAST);
    let r = carbon(&mock.url, &args, &[]).await;
    assert_eq!(r.code, 0, "{}\n{}", r.stdout, r.stderr);
    let names: Vec<String> = mock.tool_calls().into_iter().map(|(t, _)| t).collect();
    let names: Vec<&String> = names
        .iter()
        .filter(|n| n.starts_with("archives.") && *n != "archives.deploy_status")
        .collect();
    assert_eq!(
        names[..4],
        [
            "archives.render",
            "archives.push",
            "archives.render",
            "archives.push"
        ]
    );
    assert!(
        r.stderr
            .contains("repos/a: rendered cut v9 as commit abababababab"),
        "{}",
        r.stderr
    );
    assert!(
        r.stderr.contains("repos/b@v9: … deploy in_progress")
            || r.stderr.contains("repos/a@v9: … deploy in_progress"),
        "{}",
        r.stderr
    );
    assert!(
        r.stdout.contains("repos/a: deployed (cut v9"),
        "{}",
        r.stdout
    );
    assert!(
        r.stdout.contains("repos/b: deployed (cut v9"),
        "{}",
        r.stdout
    );
}

/// zaru ITEM-1305: a cut is the release unit, so `archive publish --cut`
/// with no tree publishes the cut, not a part of it: every tree whose remote
/// does not hold its render at the cut, each after the trees its submodule
/// links pin, and only once their push is done. A tree whose remote already
/// holds its render is not pushed, and a tree with no archive remote is not
/// rendered.
#[tokio::test]
async fn publish_with_no_tree_pushes_every_tree_of_the_cut_its_remote_lacks_pinned_first() {
    let pushed = std::sync::Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let p2 = pushed.clone();
    let mock = Mock::builder()
        .tools(CARBON_TOOLS)
        .start(move |_, _| cut_v8(p2))
        .await;
    let mut args = vec!["-w", "ws", "--json", "archive", "publish", "--cut", "v8"];
    args.extend(FAST);
    let r = carbon(&mock.url, &args, &[]).await;
    assert_eq!(r.code, 0, "{}\n{}", r.stdout, r.stderr);
    assert_eq!(*pushed.lock().unwrap(), ["repos/proto", "repos/app"]);
    let calls = mock.tool_calls();
    let rendered: Vec<&str> = calls
        .iter()
        .filter(|(t, _)| t == "archives.render")
        .map(|(_, a)| a["tree"].as_str().unwrap_or(""))
        .collect();
    assert!(!rendered.contains(&"repos/notes"), "{rendered:?}");
    assert!(rendered.contains(&"repos/site"), "{rendered:?}");
    let seq = pushes_and_reads(&calls);
    let proto = seq.iter().position(|s| s == "archives.push repos/proto");
    let app = seq.iter().position(|s| s == "archives.push repos/app");
    let (Some(proto), Some(app)) = (proto, app) else {
        panic!("{seq:?}")
    };
    assert!(
        seq[proto..app]
            .iter()
            .any(|s| s == "archives.deploy_status repos/proto"),
        "the app is pushed only once the push of the tree it pins is done: {seq:?}"
    );
    assert!(
        r.stderr.contains("repos/site: its remote already holds"),
        "{}",
        r.stderr
    );
    let out: Value = serde_json::from_str(&r.stdout).unwrap();
    let site = out["published"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["tree"] == "repos/site")
        .cloned()
        .unwrap_or(Value::Null);
    assert_eq!(site["push"], Value::Null, "{out}");
    assert_eq!(site["skipped"], "already_on_remote", "{out}");
}

/// zaru ITEM-1305: naming a tree publishes it and every tree of the cut its
/// submodule links pin, those first; a tree it does not pin is left alone.
#[tokio::test]
async fn publish_of_a_named_tree_pushes_the_trees_it_pins_first() {
    let pushed = std::sync::Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let p2 = pushed.clone();
    let mock = Mock::builder()
        .tools(CARBON_TOOLS)
        .start(move |_, _| cut_v8(p2))
        .await;
    let mut args = vec!["-w", "ws", "archive", "publish", "--cut", "v8"];
    args.push("repos/app");
    args.extend(FAST);
    let r = carbon(&mock.url, &args, &[]).await;
    assert_eq!(r.code, 0, "{}\n{}", r.stdout, r.stderr);
    assert_eq!(*pushed.lock().unwrap(), ["repos/proto", "repos/app"]);
    let rendered: Vec<String> = mock
        .tool_calls()
        .into_iter()
        .filter(|(t, _)| t == "archives.render")
        .map(|(_, a)| a["tree"].as_str().unwrap_or("").to_string())
        .collect();
    assert_eq!(rendered, ["repos/proto", "repos/app"]);
    assert!(
        r.stderr.contains("repos/app pins repos/proto"),
        "{}",
        r.stderr
    );
}

/// A push job as `archives.push` (`job`) and `archives.deploy_status`
/// (`push_job`) answer it (zaru ITEM-902), in `state` with `extra` set.
fn push_job(state: &str, extra: Value) -> Value {
    let mut job = json!({"id": "j-7", "state": state, "attempts": 0, "max_attempts": 3,
        "queued_at": "2026-12-23T00:50:00.000Z", "queue_position": null, "last_error": null,
        "next_attempt_at": null, "pushed_sha": null, "failure": null, "completed_at": null});
    for (k, v) in extra.as_object().unwrap() {
        job[k] = v.clone();
    }
    job
}

/// zaru ITEM-1725: without --wait, publish has only queued its pushes. It
/// says so and names each job; it does not say "Published".
#[tokio::test]
async fn publish_without_wait_says_its_pushes_are_queued_and_names_each_job() {
    let mock = Mock::builder()
        .tools(CARBON_TOOLS)
        .start(|_, _| {
            handler(|name, args| match name {
                "snapshots.materialize" => Reply::Json(cut_of(&["repos/a"])),
                "trees.get" => Reply::Json(tree_with_remote()),
                "archives.render" => {
                    Reply::Json(json!({"commit_sha1": "ab".repeat(20), "cut": args["cut"]}))
                }
                "archives.push" => {
                    let job = push_job("queued", json!({"queue_position": 3}));
                    Reply::Json(json!({"job_id": "j-7", "queued": true, "job": job}))
                }
                other => Reply::Error(format!("unexpected {other}")),
            })
        })
        .await;
    let args = ["-w", "ws", "archive", "publish", "--cut", "v9", "repos/a"];
    let r = carbon(&mock.url, &args, &[]).await;
    assert_eq!(r.code, 0, "{}\n{}", r.stdout, r.stderr);
    assert!(!r.stdout.contains("Published"), "{}", r.stdout);
    assert!(
        r.stdout
            .contains("repos/a: push queued, position 3 (job j-7)"),
        "{}",
        r.stdout
    );
}

/// zaru ITEM-1725: a cut with no run yet is reported by its push job's
/// state, not as "no runs", which a failed push would read as too.
#[tokio::test]
async fn deploy_status_reports_the_push_job_before_no_runs() {
    let cases = [
        (
            push_job("queued", json!({"queue_position": 2})),
            "repos/a: push queued, position 2 (cut v9",
        ),
        (
            push_job("running", json!({})),
            "repos/a: push running (cut v9",
        ),
        (
            push_job("retrying", json!({"last_error": "HTTP 502"})),
            "repos/a: push retrying after: HTTP 502 (cut v9",
        ),
        (
            push_job("failed", json!({"failure": "The remote refused it."})),
            "repos/a: push FAILED: The remote refused it. (cut v9",
        ),
        (push_job("done", json!({})), "repos/a: no runs (cut v9"),
    ];
    for (job, want) in cases {
        let mock = Mock::builder()
            .tools(CARBON_TOOLS)
            .start(move |_, _| {
                handler(move |name, args| match name {
                    "archives.deploy_status" => Reply::Json(json!({
                        "cut": args["cut"], "summary": "none", "runs": [], "push_job": job
                    })),
                    other => Reply::Error(format!("unexpected {other}")),
                })
            })
            .await;
        let args = [
            "-w",
            "ws",
            "-t",
            "repos/a",
            "archive",
            "deploy-status",
            "--cut",
            "v9",
        ];
        let r = carbon(&mock.url, &args, &[]).await;
        assert_eq!(r.code, 0, "{}\n{}", r.stdout, r.stderr);
        assert!(r.stdout.contains(want), "{want}: {}", r.stdout);
    }
}

/// zaru ITEM-1725: a push that waits longer than --no-runs-grace is still
/// followed; the grace starts once the push is done.
#[tokio::test]
async fn publish_wait_follows_a_push_queued_past_the_no_runs_grace() {
    let pushed = std::sync::Arc::new(std::sync::Mutex::new(None::<std::time::Instant>));
    let mock = Mock::builder()
        .tools(CARBON_TOOLS)
        .start(move |_, _| {
            handler(move |name, args| match name {
                "snapshots.materialize" => Reply::Json(cut_of(&["repos/a"])),
                "trees.get" => Reply::Json(tree_with_remote()),
                "archives.render" => {
                    Reply::Json(json!({"commit_sha1": "ab".repeat(20), "cut": args["cut"]}))
                }
                "archives.push" => {
                    *pushed.lock().unwrap() = Some(std::time::Instant::now());
                    Reply::Json(json!({"job_id": "j-7", "queued": true}))
                }
                "archives.deploy_status" => {
                    let since = pushed.lock().unwrap().map(|t| t.elapsed().as_millis());
                    let job = match since {
                        None => Value::Null,
                        Some(0..300) => push_job("queued", json!({"queue_position": 1})),
                        Some(300..700) => push_job("running", json!({})),
                        Some(_) => {
                            let mut v = deploy_reply(args["cut"].as_str().unwrap(), "success");
                            v["push_job"] = push_job("done", json!({}));
                            return Reply::Json(v);
                        }
                    };
                    Reply::Json(json!({
                        "cut": args["cut"], "summary": "none", "runs": [], "push_job": job
                    }))
                }
                other => Reply::Error(format!("unexpected {other}")),
            })
        })
        .await;
    let mut args = vec![
        "-w", "ws", "archive", "publish", "--cut", "v9", "--wait", "repos/a",
    ];
    args.extend(FAST);
    let r = carbon(&mock.url, &args, &[]).await;
    assert_eq!(r.code, 0, "{}\n{}", r.stdout, r.stderr);
    assert!(
        r.stderr.contains("repos/a@v9: push running"),
        "{}",
        r.stderr
    );
    assert!(
        r.stdout.contains("repos/a: deployed (cut v9"),
        "{}",
        r.stdout
    );
}

/// The answers of `archives.render` with `queue: true`, one per call, the last
/// repeated: its job until the archive holds the render, then the render.
async fn queued_render(answers: Vec<Value>) -> Mock {
    let calls = std::sync::atomic::AtomicUsize::new(0);
    let calls = std::sync::Arc::new(calls);
    Mock::builder()
        .tools(CARBON_TOOLS)
        .start(move |_, _| {
            let (answers, calls) = (answers.clone(), calls.clone());
            handler(move |name, _| match name {
                "archives.render" => {
                    let n = calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    Reply::Json(answers[n.min(answers.len() - 1)].clone())
                }
                other => Reply::Error(format!("unexpected {other}")),
            })
        })
        .await
}

/// A render's job as `archives.render` answers it, in `state`.
fn render_job(id: &str, state: &str, failed: Value) -> Value {
    let mut job = push_job(state, json!({"id": id, "queue_position": 2}));
    job.as_object_mut().unwrap().remove("pushed_sha");
    json!({"tree_id": "t", "tree_revision_id": 41, "cut": null, "pending_id": null,
        "job_id": id, "queued": true, "job": job, "last_failure": failed})
}

/// zaru ITEM-782: --wait queues the render and asks again until the archive
/// holds it, naming the revision that was queued: the trunk may move, and a
/// pending runs once.
#[tokio::test]
async fn render_wait_queues_the_render_and_answers_it_once_it_is_done() {
    let mock = queued_render(vec![
        render_job("j-1", "queued", Value::Null),
        render_job("j-1", "running", Value::Null),
        json!({"tree_revision_id": 41, "commit_sha1": "ab".repeat(20)}),
    ])
    .await;
    let args = [
        "-w",
        "ws",
        "-t",
        "repos/a",
        "archive",
        "render",
        "--pending",
        "p-1",
        "--wait",
        "--interval",
        "10ms",
    ];
    let r = carbon(&mock.url, &args, &[]).await;
    assert_eq!(r.code, 0, "{}\n{}", r.stdout, r.stderr);
    assert!(
        r.stderr
            .contains("repos/a: render queued, position 2 (job j-1)"),
        "{}",
        r.stderr
    );
    assert!(r.stderr.contains("repos/a: render running"), "{}", r.stderr);
    assert!(r.stdout.contains(&"ab".repeat(20)), "{}", r.stdout);
    let asked: Vec<Value> = mock.tool_calls().into_iter().map(|(_, a)| a).collect();
    assert_eq!(asked.len(), 3);
    assert_eq!(asked[0]["queue"], true);
    assert_eq!(asked[0]["pending"], "p-1");
    for again in &asked[1..] {
        assert_eq!(again["queue"], true);
        assert_eq!(again["revision_id"], 41);
        assert!(again.get("pending").is_none(), "{again}");
    }
}

/// zaru ITEM-782: the job it waited for failed, which the next answer says:
/// the wait ends with the server's sentence.
#[tokio::test]
async fn render_wait_ends_when_its_job_fails_and_says_why() {
    let failed = json!({"job_id": "j-1", "failure": "The path a occurs twice.",
        "failed_at": "2026-12-23T00:55:00.000Z"});
    let mock = queued_render(vec![
        render_job("j-1", "queued", Value::Null),
        render_job("j-2", "queued", failed),
    ])
    .await;
    let args = [
        "-w",
        "ws",
        "-t",
        "repos/a",
        "archive",
        "render",
        "--wait",
        "--interval",
        "10ms",
    ];
    let r = carbon(&mock.url, &args, &[]).await;
    assert_eq!(r.code, 1, "{}\n{}", r.stdout, r.stderr);
    assert!(
        r.stderr.contains("The path a occurs twice."),
        "{}",
        r.stderr
    );
    assert_eq!(mock.tool_calls().len(), 2);
}

/// zaru ITEM-782: --queue answers the job and stops; with neither flag the
/// call is what it was, so a server that has no `queue` still renders.
#[tokio::test]
async fn render_queues_only_when_asked() {
    let base = ["-w", "ws", "-t", "repos/a", "archive", "render"];
    let mock = queued_render(vec![render_job("j-1", "queued", Value::Null)]).await;
    let r = carbon(&mock.url, &[&base[..], &["--queue"]].concat(), &[]).await;
    assert_eq!(r.code, 0, "{}\n{}", r.stdout, r.stderr);
    assert!(r.stdout.contains("j-1"), "{}", r.stdout);
    let r = carbon(&mock.url, &base, &[]).await;
    assert_eq!(r.code, 0, "{}\n{}", r.stdout, r.stderr);
    let asked: Vec<Value> = mock.tool_calls().into_iter().map(|(_, a)| a).collect();
    assert_eq!(asked.len(), 2);
    assert_eq!(asked[0]["queue"], true);
    assert!(asked[1].get("queue").is_none(), "{}", asked[1]);
}

/// zaru ITEM-1725: a push that failed ends the wait at once, with the
/// server's sentence, rather than as a cut that shows no runs.
#[tokio::test]
async fn push_wait_ends_when_the_push_fails_and_says_why() {
    let mock = Mock::builder()
        .tools(CARBON_TOOLS)
        .start(|_, _| {
            handler(|name, args| match name {
                "archives.push" => Reply::Json(json!({"job_id": "j-7", "queued": true})),
                "archives.deploy_status" => {
                    let job = push_job("failed", json!({"failure": "The remote refused it."}));
                    Reply::Json(json!({
                        "cut": args["cut"], "summary": "none", "runs": [], "push_job": job
                    }))
                }
                other => Reply::Error(format!("unexpected {other}")),
            })
        })
        .await;
    let mut args = vec![
        "-w", "ws", "-t", "repos/a", "archive", "push", "--wait", "--cut", "v9",
    ];
    args.extend(FAST);
    let r = carbon(&mock.url, &args, &[]).await;
    assert_eq!(r.code, 1, "{}\n{}", r.stdout, r.stderr);
    assert!(
        r.stdout.contains("push FAILED: The remote refused it."),
        "{}",
        r.stdout
    );
    assert!(!r.stdout.contains("no Actions runs"), "{}", r.stdout);
}

/// zaru ITEM-1725: a pinned tree's push that failed stops the publish with
/// the server's sentence, which a failed job carries as `failure`.
#[tokio::test]
async fn publish_stops_at_a_pinned_trees_failed_push_with_its_sentence() {
    let pushed = std::sync::Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let p2 = pushed.clone();
    let mock = Mock::builder()
        .tools(CARBON_TOOLS)
        .start(move |_, _| {
            let cut = cut_v8(p2.clone());
            handler(move |name, args| {
                let proto = args["tree"] == "repos/proto";
                if name == "archives.deploy_status" && proto && !p2.lock().unwrap().is_empty() {
                    let job = push_job("failed", json!({"failure": "The remote refused it."}));
                    return Reply::Json(json!({"cut": args["cut"], "runs": [], "push_job": job}));
                }
                cut(name, args)
            })
        })
        .await;
    let mut args = vec!["-w", "ws", "archive", "publish", "--cut", "v8"];
    args.push("repos/app");
    args.extend(FAST);
    let r = carbon(&mock.url, &args, &[]).await;
    assert_ne!(r.code, 0, "{}\n{}", r.stdout, r.stderr);
    assert_eq!(*pushed.lock().unwrap(), ["repos/proto"]);
    assert!(r.stderr.contains("The remote refused it."), "{}", r.stderr);
}

#[tokio::test]
async fn push_wait_exits_1_and_names_the_failed_run() {
    let mock = Mock::builder()
        .tools(CARBON_TOOLS)
        .start(|_, _| {
            handler(|name, args| match name {
                "archives.push" => Reply::Json(json!({"job_id": "j-2", "queued": true})),
                "archives.deploy_status" => {
                    Reply::Json(deploy_reply(args["cut"].as_str().unwrap(), "failure"))
                }
                other => Reply::Error(format!("unexpected {other}")),
            })
        })
        .await;
    let mut args = vec![
        "-w", "ws", "-t", "repos/a", "archive", "push", "--wait", "--cut", "v9",
    ];
    args.extend(FAST);
    let r = carbon(&mock.url, &args, &[]).await;
    assert_eq!(r.code, 1, "{}\n{}", r.stdout, r.stderr);
    assert!(r.stdout.contains("repos/a: FAILED (cut v9"), "{}", r.stdout);
    assert!(
        r.stdout.contains("https://github.com/o/r/actions/runs/7"),
        "{}",
        r.stdout
    );
}

/// Carbon Forge ADR-0242 D5, Update of 2026-12-23: `--wait` never ends in
/// success while a workflow the push is expected to run has not reported.
#[tokio::test]
async fn deploy_wait_fails_naming_a_workflow_that_never_reported() {
    let mock = Mock::builder()
        .tools(CARBON_TOOLS)
        .start(|_, _| {
            handler(|name, _| match name {
                "archives.deploy_status" => {
                    let mut v = deploy_reply("v1", "success");
                    v["summary"] = json!("incomplete");
                    v["missing"] = json!(["publish site"]);
                    Reply::Json(v)
                }
                other => Reply::Error(format!("unexpected {other}")),
            })
        })
        .await;
    let mut args = vec!["-w", "ws", "-t", "repos/a", "archive", "deploy-status"];
    args.extend(["--cut", "v1", "--wait"]);
    args.extend(FAST);
    let r = carbon(&mock.url, &args, &[]).await;
    assert_eq!(r.code, 1, "{}\n{}", r.stdout, r.stderr);
    assert!(
        r.stdout.contains("publish site  has not reported"),
        "{}",
        r.stdout
    );
}

#[tokio::test]
async fn deploy_status_finds_the_newest_rendered_cut_and_gives_up_without_runs() {
    let mock = Mock::builder()
        .tools(CARBON_TOOLS)
        .start(|_, _| {
            handler(|name, args| match name {
                "cuts.list" => Reply::Json(json!({"cuts": [{"name": "v3"}, {"name": "v2"}]})),
                "archives.deploy_status" if args["cut"] == "v3" => {
                    // The server's own sentence.
                    Reply::Error("The archive of repos/a has no rendered cut v3; render it with archives.render and the cut, and nothing was read.".into())
                }
                "archives.deploy_status" => {
                    Reply::Json(json!({"cut": args["cut"], "summary": "none", "runs": []}))
                }
                other => Reply::Error(format!("unexpected {other}")),
            })
        })
        .await;
    let mut args = vec![
        "-w",
        "ws",
        "-t",
        "repos/a",
        "--json",
        "archive",
        "deploy-status",
        "--wait",
    ];
    args.extend(FAST);
    let r = carbon(&mock.url, &args, &[]).await;
    assert_eq!(r.code, 1, "{}\n{}", r.stdout, r.stderr);
    let v: Value = serde_json::from_str(&r.stdout).unwrap();
    assert_eq!(v["success"], false);
    assert_eq!(v["deploys"][0]["cut"], "v2");
    assert_eq!(v["deploys"][0]["outcome"], "no_runs");
}

/// Carbon Forge ADR-0242 D5: `cut status` reads the runs and deploys on
/// record for one cut from cuts.list, the newest cut unless one is named, and
/// asks no provider.
#[tokio::test]
async fn cut_status_shows_the_runs_and_deploys_of_a_cut() {
    let cut = |name: &str, runs: Value, deploys: Value| {
        json!({"name": name, "snapshot_id": SNAP, "created_by": "u", "created_at": "t",
               "runs": runs, "deploys": deploys})
    };
    let failed = json!([{"name": "ci", "status": "completed", "conclusion": "failure",
                         "evidence_class": "claim",
                         "url": "https://github.com/o/r/actions/runs/7"},
                        {"name": "deploy", "status": "in_progress", "conclusion": null, "url": null}]);
    let shipped = json!([{"deploy": "DEP-4", "environment": "production", "outcome": "succeeded",
                          "deployed_at": "2026-12-22T00:00:00.000Z",
                          "evidence_class": "provider_reported"}]);
    let newest = cut("v3", json!([]), json!([]));
    let older = cut("v2", failed, shipped);
    let mock = Mock::builder()
        .tools(CARBON_TOOLS)
        .start(move |_, _| {
            let (newest, older) = (newest.clone(), older.clone());
            handler(move |name, args| match name {
                "cuts.list" if args["offset"] == 1 => {
                    Reply::Json(json!({"cuts": [older], "next_offset": null}))
                }
                "cuts.list" => Reply::Json(json!({"cuts": [newest], "next_offset": 1})),
                other => Reply::Error(format!("unexpected {other}")),
            })
        })
        .await;
    let r = carbon(&mock.url, &["-w", "ws", "cut", "status", "v2"], &[]).await;
    assert_eq!(r.code, 0, "{}", r.stderr);
    assert_eq!(
        r.stdout.trim_end(),
        "cut v2\n  ✗ run ci: failure (claim)  https://github.com/o/r/actions/runs/7\n  … run deploy: in_progress\n  ✓ deploy DEP-4 to production: succeeded (provider_reported)"
    );
    let r = carbon(&mock.url, &["-w", "ws", "cut", "status"], &[]).await;
    assert_eq!(r.stdout.trim_end(), "cut v3\n  no run or deploy on record");
    let r = carbon(
        &mock.url,
        &["-w", "ws", "--json", "cut", "status", "v2"],
        &[],
    )
    .await;
    let v: Value = serde_json::from_str(&r.stdout).unwrap();
    assert_eq!(v["deploys"][0]["evidence_class"], "provider_reported");
    let r = carbon(&mock.url, &["-w", "ws", "cut", "status", "v9"], &[]).await;
    assert_eq!(r.code, 1);
    assert!(r.stderr.contains("no cut v9"), "{}", r.stderr);
}

/// A server whose cuts.list answers no reports is said to answer none: it is
/// never shown as a cut with nothing on record.
#[tokio::test]
async fn cut_status_refuses_a_server_that_answers_no_reports() {
    let mock = Mock::builder()
        .tools(CARBON_TOOLS)
        .start(|_, _| handler(|_, _| Reply::Json(json!({"cuts": [{"name": "v1"}]}))))
        .await;
    let r = carbon(&mock.url, &["-w", "ws", "cut", "status"], &[]).await;
    assert_eq!(r.code, 1, "{}", r.stdout);
    assert!(
        r.stderr.contains("answers no runs or deploys"),
        "{}",
        r.stderr
    );
}

#[tokio::test]
async fn api_catalog_is_canonical_and_verify_and_diff_judge_it() {
    // A server with every SCM tool marked as the API, and two tools of its own.
    let scm = carbon_cli::catalog::SCM_TOOLS;
    let mut listed: Vec<&str> = scm.to_vec();
    listed.extend(["pages.read", "vendor.tool"]);
    let mock = Mock::builder()
        .tools(&listed)
        .marked(scm)
        .server_version(Some(carbon_cli::mcp::MCP_API_VERSION))
        .start(|_, _| echo())
        .await;
    let dir = std::env::temp_dir().join(format!("carbon-api-test-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("catalog.json");
    let f = file.to_str().unwrap();

    let printed = carbon(&mock.url, &["api", "catalog"], &[]).await;
    assert_eq!(printed.code, 0, "{}", printed.stderr);
    let v: Value = serde_json::from_str(&printed.stdout).unwrap();
    let names: Vec<&str> = v["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap())
        .collect();
    let mut want = scm.to_vec();
    want.sort();
    assert_eq!(names, want, "only the marked tools, sorted");
    assert!(
        !printed.stdout.contains("carbon-scm.com/api"),
        "the marker is not kept"
    );
    assert_eq!(v["api_version"], carbon_cli::mcp::MCP_API_VERSION);
    assert_eq!(v["format"], "carbon-mcp-catalog/1");
    assert!(printed.stdout.starts_with("{\n  \"api_version\""));

    let wrote = carbon(&mock.url, &["api", "catalog", "-o", f], &[]).await;
    assert_eq!(wrote.code, 0, "{}", wrote.stderr);
    assert_eq!(std::fs::read_to_string(&file).unwrap(), printed.stdout);
    let count = format!("tools: {}", carbon_cli::catalog::SCM_TOOLS.len());
    assert!(wrote.stdout.contains(&count), "{}", wrote.stdout);

    let ok = carbon(&mock.url, &["api", "verify", f], &[]).await;
    assert_eq!(ok.code, 0, "{}{}", ok.stdout, ok.stderr);
    let same = carbon(&mock.url, &["api", "diff", f], &[]).await;
    assert_eq!(same.code, 0, "{}", same.stdout);
    assert!(same.stdout.starts_with("same surface: "));

    // Drop a tool from the file: the hash no longer holds, it is not the API,
    // and the server has one more.
    let mut edited = v.clone();
    edited["tools"]
        .as_array_mut()
        .unwrap()
        .retain(|t| t["name"] != "lanes.land");
    std::fs::write(&file, serde_json::to_string_pretty(&edited).unwrap() + "\n").unwrap();
    let bad = carbon(&mock.url, &["api", "verify", f, "--json"], &[]).await;
    assert_eq!(bad.code, 3);
    let r: Value = serde_json::from_str(&bad.stdout).unwrap();
    assert_eq!(r["valid"], false);
    assert!(
        r["failures"][0]
            .as_str()
            .unwrap()
            .contains("catalog_sha256")
    );
    assert!(
        r["failures"]
            .as_array()
            .unwrap()
            .iter()
            .any(|f| f.as_str().unwrap().contains(&format!(
                "lacks 1 of the {} SCM tools",
                carbon_cli::catalog::SCM_TOOLS.len()
            ))),
        "{r}"
    );
    let differs = carbon(&mock.url, &["api", "diff", f], &[]).await;
    assert_eq!(differs.code, 3);
    assert!(
        differs.stdout.contains("+ lanes.land"),
        "{}",
        differs.stdout
    );
}

#[tokio::test]
async fn api_catalog_refuses_a_server_that_marks_no_tool() {
    let mock = Mock::builder()
        .tools(&["trees.get", "pages.read"])
        .start(|_, _| echo())
        .await;
    let r = carbon(&mock.url, &["api", "catalog"], &[]).await;
    assert_eq!(r.code, 1);
    assert!(
        r.stderr
            .contains("marks none of its 2 tools as the Carbon MCP API"),
        "{}",
        r.stderr
    );
}

#[tokio::test]
async fn api_catalog_and_diff_refuse_a_token_that_sees_part_of_the_api() {
    // tools/list answers what the token may see: a token without the full
    // preset is offered only some of the SCM tools. Within one major version
    // the API only adds, so the server serves them all, and a partial capture
    // would be a catalog that is not the API.
    let hidden = [
        "archives.push",
        "hooks.create",
        "hooks.delete",
        "hooks.list",
        "hooks.test",
        "tokens.mint_execution",
        "tokens.revoke_execution",
        "snapshots.revert",
        "snapshots.void",
        "trees.set_visibility",
        "trees.blame_truncate",
        "clearances.review",
        "clearances.resolve_thread",
        "clearances.apply_suggestion",
        "archives.set_remote",
    ];
    let seen: Vec<&str> = carbon_cli::catalog::SCM_TOOLS
        .iter()
        .copied()
        .filter(|t| !hidden.contains(t))
        .collect();
    assert_eq!(
        seen.len(),
        carbon_cli::catalog::SCM_TOOLS.len() - hidden.len()
    );
    let sees = format!(
        "this token sees {} of the {} SCM tools",
        seen.len(),
        carbon_cli::catalog::SCM_TOOLS.len()
    );
    let mock = Mock::builder()
        .tools(&seen)
        .marked(&seen)
        .server_version(Some(carbon_cli::mcp::MCP_API_VERSION))
        .start(|_, _| echo())
        .await;

    let r = carbon(&mock.url, &["api", "catalog"], &[]).await;
    assert_eq!(r.code, 1, "{}", r.stdout);
    assert!(
        r.stdout.is_empty(),
        "no partial catalog is printed: {}",
        r.stdout
    );
    assert!(r.stderr.contains(&sees), "{}", r.stderr);
    assert!(r.stderr.contains("hooks.test"), "{}", r.stderr);
    assert!(r.stderr.contains("every SCM tool"), "{}", r.stderr);

    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("catalog.json");
    let w = carbon(
        &mock.url,
        &["api", "catalog", "-o", file.to_str().unwrap()],
        &[],
    )
    .await;
    assert_eq!(w.code, 1);
    assert!(!file.exists(), "no partial catalog is written");

    std::fs::write(&file, "{}").unwrap();
    let d = carbon(&mock.url, &["api", "diff", file.to_str().unwrap()], &[]).await;
    assert_eq!(d.code, 1, "{}", d.stdout);
    assert!(d.stderr.contains(&sees), "{}", d.stderr);
}

#[tokio::test]
async fn api_catalog_captures_another_major_version_as_it_is() {
    // Another major version may define another set of tools: with
    // --ignore-version the capture is what that server marks.
    let tools = ["trees.get", "blobs.get"];
    let mock = Mock::builder()
        .tools(&tools)
        .marked(&tools)
        .server_version(Some("99.0.0"))
        .start(|_, _| echo())
        .await;
    let r = carbon(&mock.url, &["api", "catalog", "--ignore-version"], &[]).await;
    assert_eq!(r.code, 0, "{}", r.stderr);
    let v: Value = serde_json::from_str(&r.stdout).unwrap();
    assert_eq!(v["tools"].as_array().unwrap().len(), 2);
    assert_eq!(v["api_version"], "99.0.0");
}

// ------------------------------------------------------------ profiles (carbon-scm ADR-0011)

/// A config file holding `text`, and its path; the directory lives as long
/// as the returned guard.
fn config_with(text: &str) -> (tempfile::TempDir, String) {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("config.toml");
    std::fs::write(&path, text).unwrap();
    let s = path.display().to_string();
    (tmp, s)
}

#[tokio::test]
async fn auth_status_names_the_profile_and_refuses_a_bad_name() {
    let mock = Mock::builder().start(|_, _| echo()).await;
    let (_tmp, cfg) = config_with("[profiles.release]\n\n[profiles.ci]\n");
    let env = [("CARBON_CONFIG", cfg.as_str())];
    let named = carbon(
        &mock.url,
        &["--profile", "release", "auth", "status", "--json"],
        &env,
    )
    .await;
    assert_eq!(named.code, 0, "{}", named.stderr);
    let v: Value = serde_json::from_str(&named.stdout).unwrap();
    assert_eq!(v["profile"], "release");
    let plain = carbon(&mock.url, &["auth", "status", "--json"], &env).await;
    let v: Value = serde_json::from_str(&plain.stdout).unwrap();
    assert_eq!(v["profile"], "default");
    let by_env = carbon(
        &mock.url,
        &["auth", "status", "--json"],
        &[("CARBON_CONFIG", cfg.as_str()), ("CARBON_PROFILE", "ci")],
    )
    .await;
    let v: Value = serde_json::from_str(&by_env.stdout).unwrap();
    assert_eq!(v["profile"], "ci");
    let bad = carbon(
        &mock.url,
        &["--profile", "Rel ease", "auth", "status"],
        &env,
    )
    .await;
    assert_ne!(bad.code, 0);
    assert!(
        bad.stderr
            .contains("A profile name is 1 to 32 lowercase letters, digits and dashes."),
        "{}",
        bad.stderr
    );
}

#[tokio::test]
async fn a_profile_never_made_is_refused_before_any_request() {
    let mock = echo_server().await;
    let r = carbon(
        &mock.url,
        &["--profile", "ghost", "-w", "ws", "lane", "get", "x"],
        &[],
    )
    .await;
    assert_eq!(r.code, 1, "{}", r.stderr);
    assert!(
        r.stderr.contains(
            "No profile `ghost`. Create it with `carbon config profiles create ghost`, or sign in with `carbon --profile ghost auth login`."
        ),
        "{}",
        r.stderr
    );
    assert!(mock.requests().is_empty(), "a request was sent");
}

#[tokio::test]
async fn each_profile_keeps_its_own_server_and_workspace() {
    let mock = echo_server().await;
    let (_tmp, cfg) = config_with(&format!(
        "server = \"https://default.invalid/api/mcp\"\nworkspace = \"w-default\"\n\n[profiles.agent-a]\nserver = \"{url}\"\nworkspace = \"w-a\"\n\n[profiles.agent-b]\nserver = \"{url}\"\n",
        url = mock.url
    ));
    let env = [("CARBON_CONFIG", cfg.as_str()), ("CARBON_SERVER", "")];
    let r = carbon(
        "unused",
        &["--profile", "agent-a", "lane", "get", "x"],
        &env,
    )
    .await;
    assert_eq!(r.code, 0, "{}", r.stderr);
    assert_eq!(mock.tool_calls()[0].1["workspace"], "w-a");
    // agent-b has its own server and no workspace: it never borrows the
    // default profile's.
    let r = carbon(
        "unused",
        &["--profile", "agent-b", "lane", "get", "x"],
        &env,
    )
    .await;
    assert_eq!(r.code, 1);
    assert!(r.stderr.contains("no workspace"), "{}", r.stderr);
    assert_eq!(mock.tool_calls().len(), 1);
}

#[tokio::test]
async fn the_flag_then_the_environment_then_the_active_profile_choose() {
    let mock = echo_server().await;
    let (_tmp, cfg) = config_with(&format!(
        "active = \"agent-a\"\nserver = \"{url}\"\nworkspace = \"w-default\"\n\n[profiles.agent-a]\nserver = \"{url}\"\nworkspace = \"w-a\"\n",
        url = mock.url
    ));
    let cfg_env = ("CARBON_CONFIG", cfg.as_str());
    let active = carbon(
        "unused",
        &["lane", "get", "x"],
        &[cfg_env, ("CARBON_SERVER", "")],
    )
    .await;
    assert_eq!(active.code, 0, "{}", active.stderr);
    let by_env = carbon(
        "unused",
        &["lane", "get", "x"],
        &[
            cfg_env,
            ("CARBON_SERVER", ""),
            ("CARBON_PROFILE", "default"),
        ],
    )
    .await;
    assert_eq!(by_env.code, 0, "{}", by_env.stderr);
    let by_flag = carbon(
        "unused",
        &["--profile", "agent-a", "lane", "get", "x"],
        &[
            cfg_env,
            ("CARBON_SERVER", ""),
            ("CARBON_PROFILE", "default"),
        ],
    )
    .await;
    assert_eq!(by_flag.code, 0, "{}", by_flag.stderr);
    let seen: Vec<Value> = mock
        .tool_calls()
        .into_iter()
        .map(|(_, a)| a["workspace"].clone())
        .collect();
    assert_eq!(seen, vec![json!("w-a"), json!("w-default"), json!("w-a")]);
}

#[tokio::test]
async fn config_profiles_create_activate_list_and_delete() {
    let mock = echo_server().await;
    let tmp = tempfile::tempdir().unwrap();
    let cfg = tmp.path().join("config.toml").display().to_string();
    let env = [("CARBON_CONFIG", cfg.as_str())];
    let made = carbon(
        &mock.url,
        &[
            "--server",
            &mock.url,
            "-w",
            "w-a",
            "config",
            "profiles",
            "create",
            "agent-a",
            "--activate",
        ],
        &env,
    )
    .await;
    assert_eq!(made.code, 0, "{}", made.stderr);
    let text = std::fs::read_to_string(&cfg).unwrap();
    assert!(text.contains("active = \"agent-a\""), "{text}");
    assert!(text.contains("[profiles.agent-a]"), "{text}");
    assert!(text.contains("workspace = \"w-a\""), "{text}");
    // A setting that comes only from the environment is not written.
    let env_only = carbon(
        &mock.url,
        &["config", "profiles", "create", "agent-b"],
        &env,
    )
    .await;
    assert_eq!(env_only.code, 0, "{}", env_only.stderr);
    let again = carbon(
        &mock.url,
        &["config", "profiles", "create", "agent-a"],
        &env,
    )
    .await;
    assert_eq!(again.code, 1);
    assert!(again.stderr.contains("already exists"), "{}", again.stderr);

    let list = carbon(&mock.url, &["config", "profiles", "list", "--json"], &env).await;
    assert_eq!(list.code, 0, "{}", list.stderr);
    let v: Value = serde_json::from_str(&list.stdout).unwrap();
    assert_eq!(v["active"], "agent-a");
    let names: Vec<&str> = v["profiles"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["default", "agent-a", "agent-b"]);
    assert_eq!(v["profiles"][1]["server"], json!(mock.url));
    assert_eq!(v["profiles"][1]["workspace"], "w-a");
    assert_eq!(v["profiles"][2]["server"], Value::Null);

    let back = carbon(
        &mock.url,
        &["config", "profiles", "activate", "default"],
        &env,
    )
    .await;
    assert_eq!(back.code, 0, "{}", back.stderr);
    assert!(!std::fs::read_to_string(&cfg).unwrap().contains("active"));

    let keep = carbon(
        &mock.url,
        &["config", "profiles", "delete", "default"],
        &env,
    )
    .await;
    assert_eq!(keep.code, 1);
    assert!(
        keep.stderr.contains(
            "The default profile cannot be deleted; sign it out with `carbon auth logout`."
        ),
        "{}",
        keep.stderr
    );
    let gone = carbon(
        &mock.url,
        &["config", "profiles", "delete", "agent-a"],
        &env,
    )
    .await;
    assert_eq!(gone.code, 0, "{}", gone.stderr);
    let text = std::fs::read_to_string(&cfg).unwrap();
    assert!(!text.contains("agent-a"), "{text}");
    assert!(text.contains("[profiles.agent-b]"), "{text}");
    assert!(mock.requests().is_empty(), "a request was sent");
}

#[tokio::test]
async fn auth_list_shows_every_profile_and_never_a_token() {
    let mock = echo_server().await;
    let (_tmp, cfg) = config_with(&format!(
        "active = \"agent-a\"\nworkspace = \"w-default\"\n\n[profiles.agent-a]\nserver = \"{url}\"\nworkspace = \"w-a\"\n",
        url = mock.url
    ));
    let r = carbon(
        &mock.url,
        &["auth", "list", "--json"],
        &[("CARBON_CONFIG", cfg.as_str())],
    )
    .await;
    assert_eq!(r.code, 0, "{}", r.stderr);
    assert!(!r.stdout.contains(TOKEN) && !r.stderr.contains(TOKEN));
    let v: Value = serde_json::from_str(&r.stdout).unwrap();
    let p = v["profiles"].as_array().unwrap();
    assert_eq!(p.len(), 2);
    assert_eq!(p[0]["name"], "default");
    assert_eq!(p[0]["active"], false);
    assert_eq!(p[0]["workspace"], "w-default");
    assert_eq!(p[1]["name"], "agent-a");
    assert_eq!(p[1]["active"], true);
    assert_eq!(p[1]["server"], json!(mock.url));
    // The tests run with the keychain off.
    assert_eq!(p[1]["sign_in"], "keychain_off");
    assert!(mock.requests().is_empty(), "auth list called a server");
}

#[cfg(unix)]
#[tokio::test]
async fn exec_tells_the_child_its_profile() {
    let mock = echo_server().await;
    let (_tmp, cfg) = config_with(&format!(
        "[profiles.agent-a]\nserver = \"{url}\"\nworkspace = \"w-a\"\n",
        url = mock.url
    ));
    let r = carbon(
        "unused",
        &[
            "--profile",
            "agent-a",
            "exec",
            "--",
            "sh",
            "-c",
            "echo \"profile=$CARBON_PROFILE ws=$CARBON_WORKSPACE server=$CARBON_SERVER\"",
        ],
        &[("CARBON_CONFIG", cfg.as_str()), ("CARBON_SERVER", "")],
    )
    .await;
    assert_eq!(r.code, 0, "{}", r.stderr);
    assert!(
        r.stdout
            .contains(&format!("profile=agent-a ws=w-a server={}", mock.url)),
        "{}",
        r.stdout
    );
    assert!(!r.stdout.contains(TOKEN) && !r.stderr.contains(TOKEN));
}

// ------------------------------------------------ a write with no answer

#[tokio::test]
async fn a_write_without_an_answer_is_sent_once_and_names_the_call_that_shows_it() {
    let mock = Mock::builder()
        .tools(CARBON_TOOLS)
        .start(|_, _| handler(|_, _| Reply::Http(502, "bad gateway".into())))
        .await;
    let r = carbon(
        &mock.url,
        &[
            "call",
            "snapshots.cut",
            r#"{"workspace":"w-1","scope":"workspace","name":"v1"}"#,
        ],
        &[],
    )
    .await;
    assert_eq!(r.code, 1, "{}", r.stderr);
    assert_eq!(mock.tool_calls().len(), 1);
    for said in [
        "snapshots.cut: HTTP 502",
        "may have done it",
        "did not send it again",
        "`carbon call cuts.list`",
    ] {
        assert!(r.stderr.contains(said), "{said}: {}", r.stderr);
    }
}

#[tokio::test]
async fn a_write_whose_connection_drops_says_that_it_may_have_been_done() {
    // The server's task dies with the request in hand, which closes the
    // connection with no answer.
    let mock = Mock::builder()
        .tools(CARBON_TOOLS)
        .start(|_, _| handler(|_, _| panic!("the connection drops here, as this test asks")))
        .await;
    let r = carbon(
        &mock.url,
        &["call", "lanes.create", r#"{"workspace":"w-1","label":"x"}"#],
        &[],
    )
    .await;
    assert_eq!(r.code, 1, "{}", r.stderr);
    assert_eq!(mock.tool_calls().len(), 1);
    assert!(
        r.stderr.contains("no answer came from the server")
            && r.stderr.contains("may have done it")
            && r.stderr.contains("`carbon call lanes.list`"),
        "{}",
        r.stderr
    );
}

#[tokio::test]
async fn a_keyed_write_without_an_answer_says_to_send_the_same_key() {
    let mock = Mock::builder()
        .tools(CARBON_TOOLS)
        .start(|_, _| handler(|_, _| Reply::Http(502, "bad gateway".into())))
        .await;
    let r = carbon(
        &mock.url,
        &[
            "call",
            "lanes.land",
            r#"{"workspace":"w-1","label":"x","idempotency_key":"k-1"}"#,
        ],
        &[],
    )
    .await;
    assert_eq!(r.code, 1, "{}", r.stderr);
    assert_eq!(mock.tool_calls().len(), 1);
    assert!(
        r.stderr.contains("with the same idempotency_key"),
        "{}",
        r.stderr
    );
}

#[tokio::test]
async fn a_read_without_an_answer_and_a_refused_write_say_nothing_of_it() {
    let mock = Mock::builder()
        .tools(CARBON_TOOLS)
        .read_only(&["lanes.get"])
        .start(|_, _| {
            handler(|tool, _| match tool {
                "lanes.get" => Reply::Http(502, "bad gateway".into()),
                _ => Reply::Rpc(-32004, "the label is taken".into(), json!({})),
            })
        })
        .await;
    for args in [
        ["call", "lanes.get", r#"{"workspace":"w-1","label":"x"}"#],
        ["call", "lanes.create", r#"{"workspace":"w-1","label":"x"}"#],
    ] {
        let r = carbon(&mock.url, &args, &[]).await;
        assert_eq!(r.code, 1, "{}", r.stderr);
        assert!(!r.stderr.contains("may have done it"), "{}", r.stderr);
    }
    assert_eq!(mock.tool_calls().len(), 2);
}

// ------------------------------------------------ rate limits (zaru ITEM-1071)

#[tokio::test]
async fn a_rate_limited_request_waits_as_the_server_asks_and_goes_on() {
    let mock = Mock::builder()
        .tools(CARBON_TOOLS)
        .read_only(&["lanes.get"])
        .rate_limit(2)
        .start(|_, _| echo())
        .await;
    let r = carbon(&mock.url, &["-w", "w-1", "lane", "get", "x"], &[]).await;
    assert_eq!(r.code, 0, "{}", r.stderr);
    assert_eq!(mock.limited(), 2);
    assert_eq!(
        r.stderr
            .matches("carbon: the server is rate limiting this token (HTTP 429); trying again in ")
            .count(),
        2,
        "{}",
        r.stderr
    );
    // The call itself reached the server once.
    let calls: Vec<String> = mock.tool_calls().into_iter().map(|(n, _)| n).collect();
    assert_eq!(calls, ["lanes.get"]);
}

#[tokio::test]
async fn a_rate_limit_that_outlasts_the_wait_stops_saying_so() {
    let mock = Mock::builder()
        .tools(CARBON_TOOLS)
        .read_only(&["lanes.get"])
        .rate_limit(1000)
        .start(|_, _| echo())
        .await;
    let started = std::time::Instant::now();
    let r = carbon(
        &mock.url,
        &["-w", "w-1", "lane", "get", "x"],
        &[("CARBON_RATE_LIMIT_WAIT", "2")],
    )
    .await;
    assert_eq!(r.code, 1, "{}", r.stderr);
    assert!(started.elapsed() < std::time::Duration::from_secs(10));
    assert!(
        r.stderr.contains("HTTP 429") && r.stderr.contains("gave up after waiting"),
        "{}",
        r.stderr
    );
    // CARBON_RATE_LIMIT_WAIT=0 never waits.
    let mock = Mock::builder()
        .tools(CARBON_TOOLS)
        .read_only(&["lanes.get"])
        .rate_limit(1)
        .start(|_, _| echo())
        .await;
    let r = carbon(
        &mock.url,
        &["-w", "w-1", "lane", "get", "x"],
        &[("CARBON_RATE_LIMIT_WAIT", "0")],
    )
    .await;
    assert_eq!(r.code, 1, "{}", r.stderr);
    assert_eq!(mock.limited(), 1);
    assert!(!r.stderr.contains("trying again"), "{}", r.stderr);
}

#[tokio::test]
async fn a_rate_limited_write_is_sent_again_only_with_an_idempotency_key() {
    // Without a key the write is not repeated: carbon cannot know it did not run.
    let mock = Mock::builder()
        .tools(CARBON_TOOLS)
        .read_only(&["lanes.get"])
        .rate_limit(1)
        .start(|_, _| echo())
        .await;
    let r = carbon(
        &mock.url,
        &["call", "lanes.create", r#"{"workspace":"w-1","label":"x"}"#],
        &[],
    )
    .await;
    assert_eq!(r.code, 1, "{}", r.stderr);
    assert_eq!(mock.limited(), 1);
    assert!(!r.stderr.contains("trying again"), "{}", r.stderr);
    assert!(
        r.stderr.contains("HTTP 429") && r.stderr.contains("not sent again"),
        "{}",
        r.stderr
    );
    assert!(mock.tool_calls().is_empty());
    // With one, it is.
    let mock = Mock::builder()
        .tools(CARBON_TOOLS)
        .read_only(&["lanes.get"])
        .rate_limit(1)
        .start(|_, _| echo())
        .await;
    let r = carbon(
        &mock.url,
        &[
            "call",
            "lanes.create",
            r#"{"workspace":"w-1","label":"x","idempotency_key":"k-1"}"#,
        ],
        &[],
    )
    .await;
    assert_eq!(r.code, 0, "{}", r.stderr);
    assert_eq!(mock.limited(), 1);
    assert_eq!(
        r.stderr.matches("trying again in ").count(),
        1,
        "{}",
        r.stderr
    );
    let calls: Vec<String> = mock.tool_calls().into_iter().map(|(n, _)| n).collect();
    assert_eq!(calls, ["lanes.create"]);
}

// ------------------------------------------------ the file token store (zaru ITEM-1069)

/// [`carbon`] with `input` on standard input.
async fn carbon_stdin(server: &str, args: &[&str], extra_env: &[(&str, &str)], input: &str) -> Run {
    use std::io::Write as _;
    let server = server.to_string();
    let args: Vec<String> = args.iter().map(|s| s.to_string()).collect();
    let extra: Vec<(String, String)> = extra_env
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
    let input = input.to_string();
    tokio::task::spawn_blocking(move || {
        let cfg =
            std::env::temp_dir().join(format!("carbon-test-no-config-{}", std::process::id()));
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_carbon"));
        cmd.args(&args)
            .env_remove("CARBON_WORKSPACE")
            .env_remove("CARBON_TREE")
            .env_remove("CARBON_INSTANCE")
            .env("CARBON_SERVER", &server)
            .env("CARBON_TOKEN", TOKEN)
            .env("CARBON_KEYRING", "off")
            .env("CARBON_CONFIG", cfg.join("config.toml"))
            .env("CARBON_CACHE_DIR", fresh_cache_dir())
            .env("CARBON_SITE_URL", "http://127.0.0.1:9")
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped());
        for (k, v) in &extra {
            cmd.env(k, v);
        }
        let mut child = cmd.spawn().unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(input.as_bytes())
            .unwrap();
        let Output {
            status,
            stdout,
            stderr,
        } = child.wait_with_output().unwrap();
        Run {
            code: status.code().unwrap_or(-1),
            stdout: String::from_utf8_lossy(&stdout).into_owned(),
            stderr: String::from_utf8_lossy(&stderr).into_owned(),
        }
    })
    .await
    .unwrap()
}

const FILE_TOKEN: &str = "file_tok_789";

#[tokio::test]
async fn a_file_store_keeps_the_token_in_a_private_file_and_status_names_it() {
    let mock = Mock::builder()
        .tools(CARBON_TOOLS)
        .accept(&[FILE_TOKEN])
        .start(|_, _| echo())
        .await;
    let tmp = tempfile::tempdir().unwrap();
    let store = tmp.path().join("tokens");
    let store_s = store.to_str().unwrap().to_string();
    let env = [
        ("CARBON_KEYRING", "file"),
        ("CARBON_TOKEN_DIR", store_s.as_str()),
        ("CARBON_SYSTEMD_CREDS", "off"),
        ("CARBON_TOKEN", ""),
    ];
    let r = carbon_stdin(
        &mock.url,
        &["auth", "login", "--with-token", "--no-verify"],
        &env,
        &format!("{FILE_TOKEN}\n"),
    )
    .await;
    assert_eq!(r.code, 0, "{}", r.stderr);
    assert!(!r.stdout.contains(FILE_TOKEN) && !r.stderr.contains(FILE_TOKEN));
    let files: Vec<_> = std::fs::read_dir(&store)
        .unwrap()
        .map(|e| e.unwrap().path())
        .collect();
    assert_eq!(files.len(), 1, "{files:?}");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&store), 0o700);
        assert_eq!(mode(&files[0]), 0o600);
    }

    let r = carbon(&mock.url, &["--json", "auth", "status"], &env).await;
    assert_eq!(r.code, 0, "{}", r.stderr);
    let v: Value = serde_json::from_str(&r.stdout).unwrap();
    assert_eq!(v["token_source"], "file");
    assert_eq!(v["token_store"], "file");
    assert_eq!(v["token_store_protection"], "plaintext");
    let r = carbon(&mock.url, &["auth", "status"], &env).await;
    assert!(
        r.stdout.contains(&format!(
            "token store: files in {store_s}, plaintext (mode 0600)\n"
        )),
        "{}",
        r.stdout
    );

    // A call carries the token the file holds.
    let r = carbon(&mock.url, &["-w", "w-1", "lane", "get", "x"], &env).await;
    assert_eq!(r.code, 0, "{}", r.stderr);
    assert!(
        mock.requests()
            .iter()
            .filter(|s| s.method == "tools/call")
            .all(|s| s.headers.get("authorization").map(String::as_str)
                == Some(&format!("Bearer {FILE_TOKEN}") as &str))
    );
}

#[tokio::test]
async fn a_profile_names_its_token_store_in_the_config() {
    let mock = echo_server().await;
    let tmp = tempfile::tempdir().unwrap();
    let store_s = tmp.path().join("tokens").to_str().unwrap().to_string();
    let (_c, cfg) = config_with(&format!(
        "server = \"{}\"\ntoken_store = \"file\"\n",
        mock.url
    ));
    let env = [
        ("CARBON_CONFIG", cfg.as_str()),
        ("CARBON_SERVER", ""),
        ("CARBON_KEYRING", ""),
        ("CARBON_TOKEN_DIR", store_s.as_str()),
        ("CARBON_SYSTEMD_CREDS", "off"),
    ];
    let r = carbon("unused", &["--json", "auth", "status"], &env).await;
    assert_eq!(r.code, 0, "{}", r.stderr);
    let v: Value = serde_json::from_str(&r.stdout).unwrap();
    assert_eq!(v["token_store"], "file");

    let (_c2, bad) = config_with("token_store = \"disk\"\n");
    let r = carbon(
        "unused",
        &["auth", "status"],
        &[("CARBON_CONFIG", bad.as_str())],
    )
    .await;
    assert_eq!(r.code, 1);
    assert!(
        r.stderr.contains("`token_store` is `keychain` or `file`"),
        "{}",
        r.stderr
    );
}

#[tokio::test]
async fn migrate_refuses_while_carbon_keyring_turns_the_keychain_off() {
    let mock = echo_server().await;
    let r = carbon(&mock.url, &["auth", "migrate", "--to", "file"], &[]).await;
    assert_eq!(r.code, 1, "{}", r.stderr);
    assert!(
        r.stderr.contains(
            "`auth migrate --to file` reads the OS keychain, and CARBON_KEYRING turns it off"
        ),
        "{}",
        r.stderr
    );
    assert!(mock.tool_calls().is_empty());
}

// ------------------------------------------------ grant-backed profiles (Carbon Forge ADR-0227 D5)

const GRANT: &str = "6f1c2a3b-0000-4000-8000-0000000000a1";
/// The token the mock mints under the grant.
const MINTED: &str = "exch_MINTED_value_456";

/// A server that offers `tokens.exchange`: it mints `MINTED` under `GRANT`,
/// or answers `refusal` (a JSON-RPC code, message and data) in its place.
async fn grant_server(refusal: Option<(i64, &'static str, Value)>) -> Mock {
    let mut tools = CARBON_TOOLS.to_vec();
    tools.push("tokens.exchange");
    Mock::builder()
        .tools(&tools)
        .accept(&[MINTED])
        .start(move |_, _| {
            handler(move |name, args| match (name, &refusal) {
                ("tokens.exchange", Some((code, message, data))) => {
                    Reply::Rpc(*code, message.to_string(), data.clone())
                }
                ("tokens.exchange", None) => Reply::Json(json!({
                    "access_token": MINTED,
                    "issued_token_type": "urn:ietf:params:oauth:token-type:access_token",
                    "token_type": "Bearer",
                    "expires_in": 3600,
                    "expires_at": "2099-01-01T00:00:00Z",
                    "token_id": "6f1c2a3b-0000-4000-8000-0000000000b2",
                    "grant": {
                        "id": GRANT,
                        "seat": "worker-5",
                        "instance_id": "6f1c2a3b-0000-4000-8000-0000000000c3",
                        "workspace_ids": ["w-5"],
                        "role_cap": "editor",
                        "tools": ["lanes.get"],
                        "expires_at": "2099-01-08T00:00:00Z"
                    },
                    "session": {"id": "6f1c2a3b-0000-4000-8000-0000000000d4", "label": args["session_label"]}
                })),
                _ => Reply::Json(json!({"tool": name, "arguments": args})),
            })
        })
        .await
}

/// A config with the grant-backed profile `worker-5` on `url`.
fn grant_config(url: &str) -> (tempfile::TempDir, String) {
    config_with(&format!(
        "[profiles.worker-5]\nserver = \"{url}\"\nworkspace = \"w-5\"\ngrant = \"{GRANT}\"\n"
    ))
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
async fn a_grant_profile_exchanges_and_acts_with_the_minted_token() {
    let mock = grant_server(None).await;
    let (_tmp, cfg) = grant_config(&mock.url);
    let r = carbon(
        "unused",
        &["--profile", "worker-5", "lane", "get", "x"],
        &[("CARBON_CONFIG", cfg.as_str()), ("CARBON_SERVER", "")],
    )
    .await;
    assert_eq!(r.code, 0, "{}", r.stderr);
    let calls = mock.tool_calls();
    assert_eq!(calls.len(), 2, "{calls:?}");
    assert_eq!(calls[0].0, "tokens.exchange");
    // The grant, the profile's name as the session label and the client,
    // nothing else: no refresh token is ever asked for.
    assert_eq!(
        calls[0].1,
        json!({"grant": GRANT, "session_label": "worker-5", "client": CLIENT})
    );
    assert_eq!(calls[1].0, "lanes.get");
    assert_eq!(calls[1].1["workspace"], "w-5");
    // The person's credential only exchanges; the call acts with the minted token.
    assert_eq!(
        bearers(&mock),
        vec![
            ("tokens.exchange".to_string(), format!("Bearer {TOKEN}")),
            ("lanes.get".to_string(), format!("Bearer {MINTED}")),
        ]
    );
    for out in [&r.stdout, &r.stderr] {
        assert!(!out.contains(TOKEN) && !out.contains(MINTED), "{out}");
    }
}

/// zaru ITEM-1065: agents sharing one grant-backed profile each open their
/// own session on the seat. `--session <name>`, or CARBON_SESSION, exchanges
/// with the label `<profile>/<name>`; without one, the label is the
/// profile's name.
#[tokio::test]
async fn a_named_session_exchanges_under_its_own_label() {
    let mock = grant_server(None).await;
    for (args, env_session) in [
        (
            vec![
                "--profile",
                "worker-5",
                "--session",
                "w-renew",
                "lane",
                "get",
                "x",
            ],
            None,
        ),
        (
            vec!["--profile", "worker-5", "lane", "get", "x"],
            Some("w-api"),
        ),
    ] {
        let (_tmp, cfg) = grant_config(&mock.url);
        let mut env = vec![("CARBON_CONFIG", cfg.as_str()), ("CARBON_SERVER", "")];
        if let Some(s) = env_session {
            env.push(("CARBON_SESSION", s));
        }
        let r = carbon("unused", &args, &env).await;
        assert_eq!(r.code, 0, "{args:?}: {}", r.stderr);
    }
    let labels: Vec<Value> = mock
        .tool_calls()
        .into_iter()
        .filter(|(n, _)| n == "tokens.exchange")
        .map(|(_, a)| a["session_label"].clone())
        .collect();
    assert_eq!(
        labels,
        vec![json!("worker-5/w-renew"), json!("worker-5/w-api")]
    );
}

/// Each named session holds its own exchanged token in the profile's store
/// and reuses it; `auth logout` with `--session` drops that session's only,
/// and without it every session's the profile holds (spec R13.17, R13.19).
#[tokio::test]
async fn each_named_session_holds_its_own_token_until_logout() {
    let mock = grant_server(None).await;
    let (_tmp, cfg) = grant_config(&mock.url);
    let tmp = tempfile::tempdir().unwrap();
    let store = tmp.path().join("tokens");
    let store_s = store.to_str().unwrap().to_string();
    let env = [
        ("CARBON_CONFIG", cfg.as_str()),
        ("CARBON_SERVER", ""),
        ("CARBON_KEYRING", "file"),
        ("CARBON_TOKEN_DIR", store_s.as_str()),
        ("CARBON_SYSTEMD_CREDS", "off"),
    ];
    let exchanged = |mock: &Mock| -> Vec<String> {
        mock.tool_calls()
            .into_iter()
            .filter(|(n, _)| n == "tokens.exchange")
            .map(|(_, a)| a["session_label"].as_str().unwrap_or("").to_string())
            .collect()
    };
    let run = |session: &'static str| async move {
        carbon(
            "unused",
            &[
                "--profile",
                "worker-5",
                "--session",
                session,
                "lane",
                "get",
                "x",
            ],
            &env,
        )
        .await
    };
    for s in ["w-a", "w-b", "w-a", "w-b"] {
        let r = run(s).await;
        assert_eq!(r.code, 0, "{s}: {}", r.stderr);
    }
    // One exchange a session; the second call of each reuses its held token.
    assert_eq!(exchanged(&mock), ["worker-5/w-a", "worker-5/w-b"]);
    let r = carbon(
        "unused",
        &[
            "--profile",
            "worker-5",
            "--session",
            "w-a",
            "auth",
            "logout",
        ],
        &env,
    )
    .await;
    assert_eq!(r.code, 0, "{}", r.stderr);
    for s in ["w-a", "w-b"] {
        assert_eq!(run(s).await.code, 0);
    }
    assert_eq!(
        exchanged(&mock),
        ["worker-5/w-a", "worker-5/w-b", "worker-5/w-a"]
    );
    let r = carbon("unused", &["--profile", "worker-5", "auth", "logout"], &env).await;
    assert_eq!(r.code, 0, "{}", r.stderr);
    for s in ["w-a", "w-b"] {
        assert_eq!(run(s).await.code, 0);
    }
    assert_eq!(
        exchanged(&mock),
        [
            "worker-5/w-a",
            "worker-5/w-b",
            "worker-5/w-a",
            "worker-5/w-a",
            "worker-5/w-b"
        ]
    );
}

/// A session name is 1 to 31 lowercase letters, digits and dashes, so the
/// label stays within the server's 64 characters; any other is refused
/// before any request.
#[tokio::test]
async fn a_bad_session_name_is_refused_before_any_request() {
    let mock = grant_server(None).await;
    let (_tmp, cfg) = grant_config(&mock.url);
    for bad in ["", "W-Renew", "a/b", &"x".repeat(32)] {
        let r = carbon(
            "unused",
            &[
                "--profile",
                "worker-5",
                "--session",
                bad,
                "lane",
                "get",
                "x",
            ],
            &[("CARBON_CONFIG", cfg.as_str()), ("CARBON_SERVER", "")],
        )
        .await;
        assert_eq!(r.code, 2, "{bad:?}: {}", r.stderr);
        assert!(
            r.stderr
                .contains("A session name is 1 to 31 lowercase letters, digits and dashes."),
            "{bad:?}: {}",
            r.stderr
        );
    }
    assert!(mock.tool_calls().is_empty());
}

/// An exchange refused because the seat is at its session cap stops with
/// the profile, its grant and the server's sentence naming the cap.
#[tokio::test]
async fn an_exchange_at_the_session_cap_names_the_cap() {
    let full = grant_server(Some((
        -32004,
        "Seat worker-5 is at its cap of 8 open sessions; one must end, or a person must raise the cap.",
        json!({"requestId": "r-3", "fields": {"seat": "session_cap"}}),
    )))
    .await;
    let (_tmp, cfg) = grant_config(&full.url);
    let r = carbon(
        "unused",
        &[
            "--profile",
            "worker-5",
            "--session",
            "w-9",
            "lane",
            "get",
            "x",
        ],
        &[("CARBON_CONFIG", cfg.as_str()), ("CARBON_SERVER", "")],
    )
    .await;
    assert_eq!(r.code, 1, "{}", r.stderr);
    assert!(
        r.stderr.contains(&format!(
            "The profile `worker-5` cannot act: its seat grant {GRANT} opens no session `worker-5/w-9`: Seat worker-5 is at its cap of 8 open sessions; one must end, or a person must raise the cap."
        )),
        "{}",
        r.stderr
    );
    let names: Vec<String> = full.tool_calls().into_iter().map(|(n, _)| n).collect();
    assert_eq!(names, ["tokens.exchange"]);
}

/// Carbon SCM R8.12c: an exchange refused because its seat is busy opened
/// nothing, so the same one is sent again after the seconds the server names.
#[tokio::test]
async fn an_exchange_that_finds_its_seat_busy_is_sent_again() {
    let mock = grant_server(None).await;
    mock.changes.seat_is_busy("tokens.exchange", 1);
    let (_tmp, cfg) = grant_config(&mock.url);
    let r = carbon(
        "unused",
        &["--profile", "worker-5", "lane", "get", "x"],
        &[("CARBON_CONFIG", cfg.as_str()), ("CARBON_SERVER", "")],
    )
    .await;
    assert_eq!(r.code, 0, "{}", r.stderr);
    let calls = mock.tool_calls();
    let names: Vec<&str> = calls.iter().map(|(n, _)| n.as_str()).collect();
    assert_eq!(names, ["tokens.exchange", "tokens.exchange", "lanes.get"]);
    assert_eq!(calls[0].1, calls[1].1);
    let said = "carbon: the seat is busy opening other sessions; trying again in 1 s";
    assert_eq!(r.stderr.matches(said).count(), 1, "{}", r.stderr);
}

#[tokio::test]
async fn a_seat_that_stays_busy_stops_the_command_with_the_servers_sentence() {
    for (wait, exchanges) in [("2", 2), ("0", 1)] {
        let mock = grant_server(None).await;
        mock.changes.seat_is_busy("tokens.exchange", usize::MAX);
        let (_tmp, cfg) = grant_config(&mock.url);
        let r = carbon(
            "unused",
            &["--profile", "worker-5", "lane", "get", "x"],
            &[
                ("CARBON_CONFIG", cfg.as_str()),
                ("CARBON_SERVER", ""),
                ("CARBON_RATE_LIMIT_WAIT", wait),
            ],
        )
        .await;
        assert_eq!(r.code, 1, "{wait}: {}", r.stderr);
        assert!(
            r.stderr.contains(common::SEAT_BUSY) && r.stderr.contains(GRANT),
            "{wait}: {}",
            r.stderr
        );
        let names: Vec<String> = mock.tool_calls().into_iter().map(|(n, _)| n).collect();
        assert_eq!(names, vec!["tokens.exchange"; exchanges], "{wait}");
    }
}

/// Only a busy seat is waited for: another refusal of the same code says
/// nothing of whether the exchange may be sent again.
#[tokio::test]
async fn an_exchange_refused_for_another_reason_is_sent_once() {
    for data in [
        json!({"retryAfterSec": 1}),
        json!({"fields": {"seat": "other"}, "retryAfterSec": 1}),
    ] {
        let mock = grant_server(Some((-32005, "Not now.", data.clone()))).await;
        let (_tmp, cfg) = grant_config(&mock.url);
        let r = carbon(
            "unused",
            &["--profile", "worker-5", "lane", "get", "x"],
            &[("CARBON_CONFIG", cfg.as_str()), ("CARBON_SERVER", "")],
        )
        .await;
        assert_eq!(r.code, 1, "{data}: {}", r.stderr);
        assert!(r.stderr.contains("Not now."), "{data}: {}", r.stderr);
        assert_eq!(mock.tool_calls().len(), 1, "{data}");
    }
}

/// The client a session opened by this carbon records (carbon-scm ITEM-3).
const CLIENT: &str = concat!("carbon ", env!("CARGO_PKG_VERSION"));

/// carbon-scm ITEM-3: a session opened through a grant exchange records the
/// harness and model from CARBON_HARNESS and CARBON_MODEL, and the client.
#[tokio::test]
async fn a_grant_exchange_records_the_harness_model_and_client() {
    let mock = grant_server(None).await;
    let (_tmp, cfg) = grant_config(&mock.url);
    let r = carbon(
        "unused",
        &["--profile", "worker-5", "lane", "get", "x"],
        &[
            ("CARBON_CONFIG", cfg.as_str()),
            ("CARBON_SERVER", ""),
            ("CARBON_HARNESS", "claude-code"),
            ("CARBON_MODEL", "claude-opus-5-5"),
        ],
    )
    .await;
    assert_eq!(r.code, 0, "{}", r.stderr);
    let calls = mock.tool_calls();
    assert_eq!(calls[0].0, "tokens.exchange");
    assert_eq!(
        calls[0].1,
        json!({
            "grant": GRANT,
            "session_label": "worker-5",
            "client": CLIENT,
            "harness": "claude-code",
            "model": "claude-opus-5-5"
        })
    );
    // An empty value is no value.
    let (_tmp2, cfg2) = grant_config(&mock.url);
    let r = carbon(
        "unused",
        &["--profile", "worker-5", "lane", "get", "x"],
        &[
            ("CARBON_CONFIG", cfg2.as_str()),
            ("CARBON_SERVER", ""),
            ("CARBON_HARNESS", " "),
            ("CARBON_MODEL", ""),
        ],
    )
    .await;
    assert_eq!(r.code, 0, "{}", r.stderr);
    let exchanges: Vec<Value> = mock
        .tool_calls()
        .into_iter()
        .filter(|(n, _)| n == "tokens.exchange")
        .map(|(_, a)| a)
        .collect();
    assert_eq!(
        exchanges.last().unwrap(),
        &json!({"grant": GRANT, "session_label": "worker-5", "client": CLIENT})
    );
}

/// zaru ITEM-1064: an exchange under a seat grant that answers no session
/// is refused: nothing runs unseated, and the token is not kept.
#[tokio::test]
async fn an_exchange_that_opens_no_session_is_refused_and_nothing_runs_unseated() {
    let mock = Mock::builder()
        .tools(&{
            let mut t = CARBON_TOOLS.to_vec();
            t.push("tokens.exchange");
            t
        })
        .accept(&[MINTED])
        .start(move |_, _| {
            handler(move |name, args| match name {
                "tokens.exchange" => Reply::Json(json!({
                    "access_token": MINTED,
                    "token_type": "Bearer",
                    "expires_in": 3600,
                    "grant": {"id": GRANT, "seat": null},
                    "session": null
                })),
                _ => Reply::Json(json!({"tool": name, "arguments": args})),
            })
        })
        .await;
    let (_tmp, cfg) = grant_config(&mock.url);
    let r = carbon(
        "unused",
        &["--profile", "worker-5", "lane", "get", "x"],
        &[("CARBON_CONFIG", cfg.as_str()), ("CARBON_SERVER", "")],
    )
    .await;
    assert_eq!(r.code, 1, "{}", r.stderr);
    assert!(
        r.stderr.contains(&format!(
            "The profile `worker-5` cannot act: the exchange under seat grant {GRANT} opened no session on its seat, and nothing runs unseated."
        )),
        "{}",
        r.stderr
    );
    let names: Vec<String> = mock.tool_calls().into_iter().map(|(n, _)| n).collect();
    assert_eq!(names, ["tokens.exchange"]);
    assert!(!r.stdout.contains(MINTED) && !r.stderr.contains(MINTED));
}

/// zaru ITEM-1064: `auth status --check` says which seat and session a
/// grant-backed profile holds.
#[tokio::test]
async fn auth_status_says_which_seat_and_session_a_grant_profile_holds() {
    let mock = grant_server(None).await;
    let (_tmp, cfg) = grant_config(&mock.url);
    let env = [("CARBON_CONFIG", cfg.as_str()), ("CARBON_SERVER", "")];
    let r = carbon(
        "unused",
        &["--profile", "worker-5", "auth", "status", "--check"],
        &env,
    )
    .await;
    assert_eq!(r.code, 0, "{}", r.stderr);
    assert!(
        r.stdout
            .contains("seat: worker-5, session 6f1c2a3b-0000-4000-8000-0000000000d4\n"),
        "{}",
        r.stdout
    );
    let r = carbon(
        "unused",
        &[
            "--profile",
            "worker-5",
            "--json",
            "auth",
            "status",
            "--check",
        ],
        &env,
    )
    .await;
    assert_eq!(r.code, 0, "{}", r.stderr);
    let v: Value = serde_json::from_str(&r.stdout).unwrap();
    assert_eq!(v["seat"], "worker-5");
    assert_eq!(v["session"], "6f1c2a3b-0000-4000-8000-0000000000d4");
    assert_eq!(v["session_label"], "worker-5");
    assert!(!r.stdout.contains(MINTED) && !r.stdout.contains(TOKEN));
    // zaru ITEM-1065: a named session's label, in text and JSON.
    let r = carbon(
        "unused",
        &[
            "--profile",
            "worker-5",
            "--session",
            "w-renew",
            "auth",
            "status",
            "--check",
        ],
        &env,
    )
    .await;
    assert_eq!(r.code, 0, "{}", r.stderr);
    assert!(
        r.stdout.contains("session label: worker-5/w-renew\n"),
        "{}",
        r.stdout
    );
    let r = carbon(
        "unused",
        &[
            "--profile",
            "worker-5",
            "--session",
            "w-renew",
            "--json",
            "auth",
            "status",
        ],
        &env,
    )
    .await;
    assert_eq!(r.code, 0, "{}", r.stderr);
    let v: Value = serde_json::from_str(&r.stdout).unwrap();
    assert_eq!(v["session_label"], "worker-5/w-renew");
}

#[tokio::test]
async fn a_refused_exchange_names_the_grant_and_never_falls_back() {
    let revoked = grant_server(Some((
        -32002,
        "That seat grant is revoked.",
        json!({"requestId": "r-1", "fields": {"grant": "grant_revoked"}}),
    )))
    .await;
    let (_tmp, cfg) = grant_config(&revoked.url);
    let env = [("CARBON_CONFIG", cfg.as_str()), ("CARBON_SERVER", "")];
    let r = carbon(
        "unused",
        &["--profile", "worker-5", "lane", "get", "x"],
        &env,
    )
    .await;
    assert_eq!(r.code, 1, "{}", r.stderr);
    assert!(
        r.stderr.contains(&format!(
            "The profile `worker-5` cannot act: its seat grant {GRANT} was revoked."
        )),
        "{}",
        r.stderr
    );
    // Only the exchange was called: the person's credential never acts.
    let names: Vec<String> = revoked.tool_calls().into_iter().map(|(n, _)| n).collect();
    assert_eq!(names, ["tokens.exchange"]);

    let missing = grant_server(Some((
        -32003,
        "No seat grant with that id is yours.",
        json!({"requestId": "r-2"}),
    )))
    .await;
    let (_tmp2, cfg2) = grant_config(&missing.url);
    let r = carbon(
        "unused",
        &["--profile", "worker-5", "lane", "get", "x"],
        &[("CARBON_CONFIG", cfg2.as_str()), ("CARBON_SERVER", "")],
    )
    .await;
    assert_eq!(r.code, 1, "{}", r.stderr);
    assert!(
        r.stderr.contains(&format!(
            "The profile `worker-5` cannot act: no seat grant {GRANT} is yours on {}.",
            missing.url
        )),
        "{}",
        r.stderr
    );
    assert_eq!(missing.tool_calls().len(), 1);
}

#[tokio::test]
async fn a_grant_profile_is_made_with_no_request_and_never_signs_in_itself() {
    let mock = echo_server().await;
    let tmp = tempfile::tempdir().unwrap();
    let cfg = tmp.path().join("config.toml").display().to_string();
    let env = [("CARBON_CONFIG", cfg.as_str())];
    let made = carbon(
        &mock.url,
        &[
            "--server", &mock.url, "-w", "w-5", "config", "profiles", "create", "worker-5",
            "--grant", GRANT,
        ],
        &env,
    )
    .await;
    assert_eq!(made.code, 0, "{}", made.stderr);
    let text = std::fs::read_to_string(&cfg).unwrap();
    assert!(text.contains(&format!("grant = \"{GRANT}\"")), "{text}");
    assert!(
        !text.contains("via"),
        "the default via is not written: {text}"
    );

    let login = carbon(&mock.url, &["--profile", "worker-5", "auth", "login"], &env).await;
    assert_eq!(login.code, 1, "{}", login.stderr);
    assert!(
        login.stderr.contains(
            "The profile `worker-5` signs in through its grant; sign in to its via profile with `carbon --profile default auth login`."
        ),
        "{}",
        login.stderr
    );

    let no_grant = carbon(
        &mock.url,
        &[
            "config", "profiles", "create", "worker-6", "--via", "default",
        ],
        &env,
    )
    .await;
    assert_ne!(no_grant.code, 0, "--via without --grant was taken");
    assert!(mock.requests().is_empty(), "a request was sent");

    for (text, says) in [
        (format!("grant = \"{GRANT}\"\n"), "grant"),
        (
            format!("[profiles.w]\ngrant = \"{GRANT}\"\nvia = \"w\"\n"),
            "names the profile itself",
        ),
        (
            "[profiles.w]\nvia = \"default\"\n".to_string(),
            "`via` without `grant`",
        ),
        (
            format!("[profiles.w]\ngrant = \"{GRANT}\"\nvia = \"ghost\"\n"),
            "names no profile",
        ),
        (
            format!(
                "[profiles.a]\ngrant = \"{GRANT}\"\n\n[profiles.b]\ngrant = \"{GRANT}\"\nvia = \"a\"\n"
            ),
            "is itself backed by a grant",
        ),
    ] {
        let (_t, bad) = config_with(&text);
        let r = carbon(
            &mock.url,
            &["config", "profiles", "list"],
            &[("CARBON_CONFIG", bad.as_str())],
        )
        .await;
        assert_eq!(r.code, 1, "{text}");
        assert!(r.stderr.contains(says), "{text}: {}", r.stderr);
    }
}

/// zaru ITEM-2079: a grant-backed profile keeps its tokens where its via
/// profile does, unless `--token-store` says otherwise.
#[tokio::test]
async fn a_grant_profile_takes_the_token_store_of_its_via_profile() {
    let mock = echo_server().await;
    let (_tmp, cfg) = config_with("token_store = \"file\"\n");
    let env = [("CARBON_CONFIG", cfg.as_str())];
    for args in [
        &["worker-5", "--grant", GRANT][..],
        &["worker-6", "--grant", GRANT, "--token-store", "keychain"][..],
        &["plain"][..],
    ] {
        let mut all = vec!["config", "profiles", "create"];
        all.extend(args);
        let r = carbon(&mock.url, &all, &env).await;
        assert_eq!(r.code, 0, "{}", r.stderr);
    }
    let text = std::fs::read_to_string(&cfg).unwrap();
    let table = |name: &str| {
        let from = text.find(&format!("[profiles.{name}]")).unwrap();
        let rest = &text[from + 1..];
        rest[..rest.find("\n[").unwrap_or(rest.len())].to_string()
    };
    assert!(
        table("worker-5").contains("token_store = \"file\""),
        "{text}"
    );
    assert!(
        table("worker-6").contains("token_store = \"keychain\""),
        "{text}"
    );
    assert!(!table("plain").contains("token_store"), "{text}");
}

#[tokio::test]
async fn auth_list_shows_a_grant_profile_and_its_via() {
    let mock = echo_server().await;
    let (_tmp, cfg) = grant_config(&mock.url);
    let r = carbon(
        &mock.url,
        &["auth", "list", "--json"],
        &[("CARBON_CONFIG", cfg.as_str())],
    )
    .await;
    assert_eq!(r.code, 0, "{}", r.stderr);
    let v: Value = serde_json::from_str(&r.stdout).unwrap();
    let p = &v["profiles"][1];
    assert_eq!(p["name"], "worker-5");
    assert_eq!(p["sign_in"], "grant");
    assert_eq!(p["grant"], GRANT);
    assert_eq!(p["via"], "default");
    assert!(mock.requests().is_empty(), "auth list called a server");
}

#[cfg(unix)]
#[tokio::test]
async fn exec_hands_a_grant_profile_as_its_minted_token_and_no_profile() {
    let mock = grant_server(None).await;
    let (_tmp, cfg) = grant_config(&mock.url);
    let r = carbon(
        "unused",
        &[
            "exec",
            "--",
            "sh",
            "-c",
            &format!(
                "[ \"$CARBON_TOKEN\" = \"{MINTED}\" ] && echo minted; echo \"profile=${{CARBON_PROFILE-unset}} ws=$CARBON_WORKSPACE\""
            ),
        ],
        &[
            ("CARBON_CONFIG", cfg.as_str()),
            ("CARBON_SERVER", ""),
            ("CARBON_PROFILE", "worker-5"),
        ],
    )
    .await;
    assert_eq!(r.code, 0, "{}", r.stderr);
    assert!(r.stdout.contains("minted"), "{}", r.stdout);
    assert!(r.stdout.contains("profile=unset ws=w-5"), "{}", r.stdout);
    assert!(!r.stdout.contains(MINTED) && !r.stderr.contains(MINTED));
}

// ------------------------------------------------------------ extensions (ADR-0009 D6)

/// A directory holding an executable `carbon-<name>` shell script.
#[cfg(unix)]
fn extension_dir(name: &str, script: &str) -> tempfile::TempDir {
    use std::os::unix::fs::PermissionsExt as _;
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join(format!("carbon-{name}"));
    std::fs::write(&p, format!("#!/bin/sh\n{script}\n")).unwrap();
    std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
    dir
}

#[cfg(unix)]
fn path_with(dir: &Path) -> String {
    format!(
        "{}:{}",
        dir.display(),
        std::env::var("PATH").unwrap_or_default()
    )
}

#[cfg(unix)]
#[tokio::test]
async fn an_unknown_command_runs_its_extension_with_the_exec_environment() {
    let mock = echo_server().await;
    let out = tempfile::tempdir().unwrap();
    let token_file = out.path().join("token");
    let ext = extension_dir(
        "xyz",
        &format!(
            "printf '%s|' \"$@\"; echo; echo \"server=$CARBON_SERVER ws=$CARBON_WORKSPACE tree=$CARBON_TREE inst=$CARBON_INSTANCE\"; printf '%s' \"$CARBON_TOKEN\" > {}; exit 7",
            token_file.display()
        ),
    );
    let path = path_with(ext.path());
    let r = carbon(
        &mock.url,
        &[
            "-w",
            "ws-1",
            "-t",
            "repos/x",
            "--instance",
            "acme",
            "xyz",
            "--flag",
            "a b",
            "--",
            "-w",
            "c",
        ],
        &[("PATH", &path)],
    )
    .await;
    assert_eq!(
        r.code, 7,
        "the extension's exit code is carbon's: {}",
        r.stderr
    );
    assert!(
        r.stdout.starts_with("--flag|a b|--|-w|c|\n"),
        "arguments pass unchanged: {}",
        r.stdout
    );
    assert!(
        r.stdout.contains(&format!(
            "server={} ws=ws-1 tree=repos/x inst=acme",
            mock.url
        )),
        "{}",
        r.stdout
    );
    assert_eq!(
        std::fs::read_to_string(&token_file).unwrap(),
        TOKEN,
        "the token reaches the child"
    );
    assert!(
        !r.stdout.contains(TOKEN) && !r.stderr.contains(TOKEN),
        "and carbon never prints it"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn a_built_in_command_always_wins_over_an_extension() {
    let mock = echo_server().await;
    let ext = extension_dir("version", "echo SHADOWED; exit 9");
    let path = path_with(ext.path());
    let r = carbon(&mock.url, &["version"], &[("PATH", &path)]).await;
    assert_eq!(r.code, 0, "{}", r.stderr);
    assert!(!r.stdout.contains("SHADOWED"), "{}", r.stdout);
    assert!(
        r.stdout.contains(carbon_cli::mcp::MCP_API_VERSION),
        "{}",
        r.stdout
    );
}

#[cfg(unix)]
#[tokio::test]
async fn help_lists_the_extensions_on_path() {
    let mock = echo_server().await;
    let ext = extension_dir("xyz", "exit 0");
    // A built-in's name is not listed: no extension can shadow it.
    let _ = std::fs::copy(
        ext.path().join("carbon-xyz"),
        ext.path().join("carbon-exec"),
    );
    let path = path_with(ext.path());
    for args in [&["help"][..], &["--help"][..]] {
        let r = carbon(&mock.url, args, &[("PATH", &path)]).await;
        assert_eq!(r.code, 0, "{}", r.stderr);
        assert!(r.stdout.contains("Extensions"), "{}", r.stdout);
        assert!(r.stdout.contains("  xyz "), "{}", r.stdout);
        assert!(!r.stdout.contains("carbon-exec"), "{}", r.stdout);
    }
}

#[tokio::test]
async fn an_unknown_command_without_an_extension_fails_as_before() {
    let mock = echo_server().await;
    let empty = tempfile::tempdir().unwrap();
    let path = empty.path().display().to_string();
    let r = carbon(&mock.url, &["lnae"], &[("PATH", &path)]).await;
    assert_eq!(r.code, 2);
    assert!(
        r.stderr.contains("unrecognized subcommand 'lnae'"),
        "{}",
        r.stderr
    );
    assert!(
        r.stderr.contains("a similar subcommand exists: 'lane'"),
        "{}",
        r.stderr
    );
    let h = carbon(&mock.url, &["help"], &[("PATH", &path)]).await;
    assert!(!h.stdout.contains("Extensions"), "{}", h.stdout);
}

/// `lane create` names the items the lane serves, for a workspace that
/// requires one (carbon-scm ADR-0019). With none it sends no `items`, so a
/// server that does not take the argument still opens the lane.
#[tokio::test]
async fn lane_create_names_the_items_the_lane_serves() {
    let mock = echo_server().await;
    let r = carbon(
        &mock.url,
        &[
            "-w", "ws", "lane", "create", "feat/x", "--item", "ITEM-12", "--item", "ITEM-13",
        ],
        &[],
    )
    .await;
    assert_eq!(r.code, 0, "{}", r.stderr);
    let other = "11111111-1111-4111-8111-111111111111";
    let r = carbon(
        &mock.url,
        &[
            "-w",
            "ws",
            "lane",
            "create",
            "feat/y",
            "--item",
            "ITEM-7",
            "--item-workspace",
            other,
        ],
        &[],
    )
    .await;
    assert_eq!(r.code, 0, "{}", r.stderr);
    let r = carbon(&mock.url, &["-w", "ws", "lane", "create", "feat/z"], &[]).await;
    assert_eq!(r.code, 0, "{}", r.stderr);

    let calls = mock.tool_calls();
    let created: Vec<&Value> = calls
        .iter()
        .filter(|(t, _)| t == "lanes.create")
        .map(|(_, a)| a)
        .collect();
    assert_eq!(
        created[0]["items"],
        json!([{"item": "ITEM-12"}, {"item": "ITEM-13"}])
    );
    assert_eq!(
        created[1]["items"],
        json!([{"item": "ITEM-7", "workspace": other}])
    );
    assert!(created[2].get("items").is_none());
}

#[tokio::test]
async fn lane_approve_reports_a_conclusion_at_a_composition() {
    // Carbon SCM 5.9 and 7.3a: a check on a lane branch reports success or
    // failure, bound to the Carbon-Composition its commit carries.
    let mock = Mock::builder()
        .tools(&["lanes.approve"])
        .start(|_, _| echo())
        .await;
    let hash = "cd".repeat(32);
    let runs: Vec<Vec<&str>> = vec![
        vec!["-w", "ws-9", "lane", "approve", "agent/ci"],
        vec![
            "-w",
            "ws-9",
            "lane",
            "approve",
            "agent/ci",
            "--failure",
            "--composition-hash",
            &hash,
            "--note",
            "lint failed",
        ],
        vec![
            "-w",
            "ws-9",
            "lane",
            "approve",
            "agent/ci",
            "--composition-hash",
            &hash,
        ],
    ];
    for args in &runs {
        let r = carbon(&mock.url, args, &[]).await;
        assert_eq!(r.code, 0, "{args:?}: {}", r.stderr);
    }
    let calls = mock.tool_calls();
    let tools: Vec<&str> = calls.iter().map(|(t, _)| t.as_str()).collect();
    assert_eq!(tools, vec!["lanes.approve"; 3]);
    assert_eq!(
        calls[0].1,
        json!({ "workspace": "ws-9", "lane": "agent/ci" })
    );
    assert_eq!(
        calls[1].1,
        json!({
            "workspace": "ws-9",
            "lane": "agent/ci",
            "conclusion": "failure",
            "composition_hash": hash,
            "note": "lint failed"
        })
    );
    assert_eq!(
        calls[2].1,
        json!({ "workspace": "ws-9", "lane": "agent/ci", "composition_hash": hash })
    );
}

#[tokio::test]
async fn cut_prepares_approves_and_names_a_candidate() {
    // carbon-scm ADR-0010 D1, D2: prepare, approve (success or failure, with a
    // note), then name the candidate.
    let mock = Mock::builder()
        .tools(&["snapshots.prepare", "snapshots.approve", "snapshots.cut"])
        .start(|_, _| echo())
        .await;
    let id = "9312dc7f-2efc-4200-979d-9d05a12f3f3e";
    let runs: Vec<Vec<&str>> = vec![
        vec!["-w", "ws-9", "cut", "prepare", "v2"],
        vec!["-w", "ws-9", "cut", "approve", id],
        vec![
            "-w",
            "ws-9",
            "cut",
            "approve",
            id,
            "--failure",
            "--note",
            "tests red",
        ],
        vec!["-w", "ws-9", "cut", "v2", "--candidate", id],
    ];
    for args in &runs {
        let r = carbon(&mock.url, args, &[]).await;
        assert_eq!(r.code, 0, "{args:?}: {}", r.stderr);
    }
    let calls = mock.tool_calls();
    let tools: Vec<&str> = calls.iter().map(|(t, _)| t.as_str()).collect();
    assert_eq!(
        tools,
        vec![
            "snapshots.prepare",
            "snapshots.approve",
            "snapshots.approve",
            "snapshots.cut"
        ]
    );
    assert_eq!(calls[0].1["name"], "v2");
    assert_eq!(calls[1].1["candidate"], id);
    assert!(calls[1].1.get("conclusion").is_none());
    assert!(calls[1].1.get("note").is_none());
    assert_eq!(calls[2].1["conclusion"], "failure");
    assert_eq!(calls[2].1["note"], "tests red");
    assert_eq!(calls[3].1["name"], "v2");
    assert_eq!(calls[3].1["candidate"], id);
    assert_eq!(calls[3].1["scope"], "workspace");
}

/// What the server answers of release 3 of `repos/app`, in one status.
fn tree_release(status: &str, standing: &str) -> Value {
    json!({
        "tree_path": "repos/app",
        "number": 3,
        "status": status,
        "standing": standing,
        "waiting_for": [{"kind": "ci", "tree": "repos/app", "text": "it has no run there."}],
        "content_hash": "ab".repeat(32),
        "lane": {"label": "releases/repos/app/3", "status": "open"},
        "fixes": [{"sequence": 1, "intent": "fix: the leak"}],
        "prepared_at": "2027-01-01T10:00:00.000Z",
    })
}

const RELEASE_TOOLS: &[&str] = &[
    "releases.prepare",
    "releases.get",
    "releases.make",
    "releases.abandon",
    "releases.list",
    "trees.apply_patch",
];

/// carbon-scm ADR-0025, spec 6.8: each step of a release is one command, and
/// each sends what its tool takes and nothing else.
#[tokio::test]
async fn release_carries_a_candidate_from_preparing_to_released() {
    let mock = Mock::builder()
        .tools(RELEASE_TOOLS)
        .start(|_, _| handler(|_, _| Reply::Json(tree_release("candidate", "testing"))))
        .await;
    let content = "ab".repeat(32);
    let on = ["-w", "ws-9", "-t", "repos/app", "release"];
    let steps: [&[&str]; 7] = [
        &["prepare"],
        &["show"],
        &["show", "2", "--notes"],
        &["make", "--expect", &content],
        &["make", "--dry-run"],
        &["abandon", "3", "--reason", "the wrong point"],
        &["list", "--status", "released", "--cuts", "--limit", "5"],
    ];
    for step in steps {
        let r = carbon(&mock.url, &[&on[..], step].concat(), &[]).await;
        assert_eq!(r.code, 0, "{step:?}: {}", r.stderr);
    }
    let app = |more: Value| {
        let mut args = json!({"workspace": "ws-9", "tree": "repos/app"});
        for (k, v) in more.as_object().unwrap() {
            args[k] = v.clone();
        }
        args
    };
    let want = [
        ("releases.prepare", app(json!({}))),
        ("releases.get", app(json!({}))),
        ("releases.get", app(json!({"number": 2, "notes": true}))),
        (
            "releases.make",
            app(json!({"expected_content_hash": content})),
        ),
        ("releases.make", app(json!({"dry_run": true}))),
        (
            "releases.abandon",
            app(json!({"number": 3, "reason": "the wrong point"})),
        ),
        (
            "releases.list",
            app(json!({"status": "released", "cuts": true, "limit": 5})),
        ),
    ];
    let calls = mock.tool_calls();
    assert_eq!(calls.len(), want.len());
    for ((tool, args), (want_tool, want_args)) in calls.iter().zip(&want) {
        assert_eq!((tool.as_str(), args), (*want_tool, want_args));
    }
}

/// A release is shown by its tree and its number, with how it stands, what it
/// waits for, and its fixes.
#[tokio::test]
async fn release_show_says_how_the_candidate_stands() {
    let mock = Mock::builder()
        .tools(RELEASE_TOOLS)
        .start(|_, _| handler(|_, _| Reply::Json(tree_release("candidate", "testing"))))
        .await;
    let on = ["-w", "ws-9", "-t", "repos/app", "release", "show"];
    let r = carbon(&mock.url, &on, &[]).await;
    for line in [
        "repos/app, release 3: waiting for CI",
        "lane: releases/repos/app/3 (open)",
        "waits for: it has no run there.",
        "1  fix: the leak",
    ] {
        assert!(r.stdout.contains(line), "{line}: {}", r.stdout);
    }
}

/// A fix goes on the lane of the candidate that is open now: nobody types the
/// lane, and without a candidate nothing is stored.
#[tokio::test]
async fn release_fix_patches_the_open_candidates_lane() {
    let fix = [
        "-w",
        "ws-9",
        "-t",
        "repos/app",
        "release",
        "fix",
        "--intent",
        "fix: the leak",
        "--replace",
        "src/a.rs",
        "--old",
        "x",
        "--new",
        "y",
    ];
    let mock = Mock::builder()
        .tools(RELEASE_TOOLS)
        .start(|_, _| handler(|_, _| Reply::Json(tree_release("candidate", "failed"))))
        .await;
    let r = carbon(&mock.url, &fix, &[]).await;
    assert_eq!(r.code, 0, "{}", r.stderr);
    let calls = mock.tool_calls();
    assert_eq!(calls.len(), 2);
    assert_eq!(calls[0].0, "releases.get");
    assert_eq!(calls[1].0, "trees.apply_patch");
    assert_eq!(calls[1].1["path"], "repos/app");
    assert_eq!(calls[1].1["lane"], "releases/repos/app/3");
    assert_eq!(calls[1].1["intent"], "fix: the leak");

    let none = Mock::builder()
        .tools(RELEASE_TOOLS)
        .start(|_, _| handler(|_, _| Reply::Json(tree_release("released", "released"))))
        .await;
    let r = carbon(&none.url, &fix, &[]).await;
    assert_eq!(r.code, 1);
    assert!(
        r.stderr.contains("has no open release candidate"),
        "{}",
        r.stderr
    );
    assert_eq!(none.tool_calls().len(), 1);
}

/// Only the list goes without a tree, and its cuts are one tree's.
#[tokio::test]
async fn release_names_its_tree() {
    let mock = Mock::builder()
        .tools(RELEASE_TOOLS)
        .start(|_, _| handler(|_, _| Reply::Json(json!({"releases": [], "trees": []}))))
        .await;
    let on = ["-w", "ws-9", "release"];
    let r = carbon(&mock.url, &[&on[..], &["list"]].concat(), &[]).await;
    assert_eq!(r.code, 0, "{}", r.stderr);
    assert!(r.stdout.contains("(no releases)"), "{}", r.stdout);
    assert_eq!(mock.tool_calls()[0].1, json!({"workspace": "ws-9"}));
    for step in [&["prepare"][..], &["make"], &["list", "--cuts"]] {
        let r = carbon(&mock.url, &[&on[..], step].concat(), &[]).await;
        assert_eq!(r.code, 1, "{step:?}");
        assert!(r.stderr.contains("--tree"), "{}", r.stderr);
    }
    assert_eq!(mock.tool_calls().len(), 1);
}

/// carbon-scm ADR-0010 D11, D12: a candidate moves to another point of the
/// trunk, is previewed first, and is rendered on its own branch. A plain
/// prepare sends none of the move's arguments.
#[tokio::test]
async fn cut_moves_a_candidate_and_archive_renders_one() {
    let mock = Mock::builder()
        .tools(&["snapshots.prepare", "archives.render"])
        .start(|_, _| echo())
        .await;
    let id = "9312dc7f-2efc-4200-979d-9d05a12f3f3e";
    let point = "5b0c1f4e-7d1a-4c55-9f0e-2a7a3b1c9d10";
    let prepare = ["-w", "ws-9", "cut", "prepare", "v2"];
    let to = ["--from", id, "--to", point];
    let render = ["-w", "ws-9", "-t", "repos/app", "archive", "render"];
    for args in [
        prepare.to_vec(),
        [&prepare[..], &to[..], &["--dry-run"]].concat(),
        [&prepare[..], &to[..], &["--reason", "the fix broke it"]].concat(),
        [&render[..], &["--candidate", id]].concat(),
    ] {
        let r = carbon(&mock.url, &args, &[]).await;
        assert_eq!(r.code, 0, "{args:?}: {}", r.stderr);
    }
    let calls = mock.tool_calls();
    assert_eq!(calls.len(), 4);
    assert_eq!(calls[0].1, json!({ "workspace": "ws-9", "name": "v2" }));
    assert_eq!(
        calls[1].1,
        json!({ "workspace": "ws-9", "name": "v2", "from": id, "to": point, "dry_run": true })
    );
    assert_eq!(
        calls[2].1,
        json!({ "workspace": "ws-9", "name": "v2", "from": id, "to": point,
            "reason": "the fix broke it" })
    );
    assert_eq!(calls[3].0, "archives.render");
    assert_eq!(
        calls[3].1,
        json!({ "workspace": "ws-9", "tree": "repos/app", "candidate": id })
    );
}

/// A move names both its ends, and a candidate's render nothing else to
/// render and no job: each is refused before any call.
#[tokio::test]
async fn a_half_named_move_and_a_mixed_candidate_render_are_refused() {
    let mock = Mock::builder()
        .tools(&["snapshots.prepare", "archives.render"])
        .start(|_, _| echo())
        .await;
    let id = "9312dc7f-2efc-4200-979d-9d05a12f3f3e";
    let prepare = ["-w", "ws-9", "cut", "prepare", "v2"];
    let half: [&[&str]; 4] = [
        &["--from", id],
        &["--to", id],
        &["--reason", "why"],
        &["--dry-run"],
    ];
    for more in half {
        let r = carbon(&mock.url, &[&prepare[..], more].concat(), &[]).await;
        assert_eq!(r.code, 2, "{more:?}: {}", r.stderr);
    }
    let render = [
        "-w",
        "ws-9",
        "-t",
        "repos/app",
        "archive",
        "render",
        "--candidate",
        id,
    ];
    let mixed: [&[&str]; 5] = [
        &["--cut", "v2"],
        &["--revision", "4"],
        &["--pending", id],
        &["--queue"],
        &["--wait"],
    ];
    for more in mixed {
        let r = carbon(&mock.url, &[&render[..], more].concat(), &[]).await;
        assert_eq!(r.code, 2, "{more:?}: {}", r.stderr);
        assert!(
            r.stderr.contains("cannot be used with"),
            "{more:?}: {}",
            r.stderr
        );
    }
    assert!(mock.tool_calls().is_empty());
}

/// A command line in its words.
fn argv(line: &str) -> Vec<&str> {
    line.split_whitespace().collect()
}

/// Carbon SCM R7.45: an archive command names a release of the tree by its
/// number in place of a cut, and sends nothing else that says what to read.
#[tokio::test]
async fn archive_names_a_release_in_place_of_a_cut() {
    let mock = Mock::builder()
        .tools(&["archives.render", "archives.prepare", "archives.verify"])
        .start(|_, _| echo())
        .await;
    for step in ["render", "prepare render", "verify"] {
        let line = format!("-w ws-9 -t repos/app archive {step} --release 3");
        let r = carbon(&mock.url, &argv(&line), &[]).await;
        assert_eq!(r.code, 0, "{step}: {}", r.stderr);
    }
    let with = json!({"workspace": "ws-9", "tree": "repos/app", "release": 3});
    let mut prepare = with.clone();
    prepare["action"] = json!("render");
    let want = [
        ("archives.render", &with),
        ("archives.prepare", &prepare),
        ("archives.verify", &with),
    ];
    let calls = mock.tool_calls();
    let got: Vec<(&str, &Value)> = calls.iter().map(|(t, a)| (t.as_str(), a)).collect();
    assert_eq!(got, want);
}

/// A release is the whole of what is read: a second point beside it is
/// refused before any call, and a push takes one only to follow its runs.
#[tokio::test]
async fn a_release_beside_another_point_is_refused() {
    let mock = echo_server().await;
    for line in [
        "archive render --release 3 --cut v2",
        "archive render --release 3 --revision 4",
        "archive render --release 3 --candidate c-1",
        "archive render --release 3 --pending p-1",
        "archive prepare render --release 3 --cut v2",
        "archive prepare render --release 3 --revision 4",
        "archive verify --release 3 --cut v2",
        "archive verify --release 3 --revision 4",
        "archive deploy-status --release 3 --cut v2",
        "archive push --release 3",
        "archive push --wait --release 3 --cut v2",
        "materialize out --release 3 --cut v2",
        "materialize out --release 3 --lane a/b",
        "materialize out --release 3 --revision 4",
        "materialize out --release 3 --through red",
        "tree get --release 3 --snapshot s-1",
        "tree get --release 3 --through red",
    ] {
        let args = [argv("-w ws-9 -t repos/app"), argv(line)].concat();
        let r = carbon(&mock.url, &args, &[]).await;
        assert_eq!(r.code, 2, "{line}: {}", r.stderr);
    }
    assert!(mock.tool_calls().is_empty());
}

/// The render of a release is waited for by its number: the revision its
/// answer names is the one it was made at, not what it holds.
#[tokio::test]
async fn render_wait_asks_again_by_the_release() {
    let mut queued = render_job("j-1", "queued", Value::Null);
    queued["release"] = json!(3);
    let done = json!({"tree_revision_id": 41, "release": 3, "commit_sha1": "ab".repeat(20)});
    let mock = queued_render(vec![queued, done]).await;
    let args = argv("-w ws -t repos/a archive render --release 3 --wait --interval 10ms");
    let r = carbon(&mock.url, &args, &[]).await;
    assert_eq!(r.code, 0, "{}\n{}", r.stdout, r.stderr);
    let asked = mock.tool_calls();
    assert_eq!(asked.len(), 2);
    let want = json!({"workspace": "ws", "tree": "repos/a", "release": 3, "queue": true});
    for (_, args) in &asked {
        assert_eq!(args, &want);
    }
}

/// The runs of a release are read and followed by its number, and what is
/// printed names the release, not a cut.
#[tokio::test]
async fn a_release_is_followed_to_the_end_of_its_deploy() {
    let mock = Mock::builder()
        .tools(CARBON_TOOLS)
        .start(|_, _| {
            handler(|name, args| match name {
                "archives.push" => Reply::Json(json!({"job_id": "j-1", "queued": true})),
                "archives.deploy_status" => {
                    let mut v = deploy_reply("", "success");
                    v["cut"] = Value::Null;
                    v["release"] = args["release"].clone();
                    Reply::Json(v)
                }
                other => Reply::Error(format!("unexpected {other}")),
            })
        })
        .await;
    let on = argv("-w ws -t repos/a archive");
    for step in [
        "deploy-status --release 3",
        "deploy-status --release 3 --wait",
        "push --wait --release 3",
    ] {
        let args = [on.clone(), argv(step)].concat();
        let r = carbon(&mock.url, &args, &[]).await;
        assert_eq!(r.code, 0, "{step}: {}\n{}", r.stdout, r.stderr);
        let head = "repos/a: deployed (release 3, commit ed62d2450a73)";
        assert!(r.stdout.contains(head), "{step}: {}", r.stdout);
    }
    let args = [on, argv("deploy-status --release 3 --wait --json")].concat();
    let r = carbon(&mock.url, &args, &[]).await;
    assert_eq!(r.code, 0, "{}\n{}", r.stdout, r.stderr);
    let v: Value = serde_json::from_str(&r.stdout).unwrap();
    assert_eq!(v["deploys"][0]["release"], 3);
    assert_eq!(v["deploys"][0]["cut"], Value::Null);
    assert_eq!(v["deploys"][0]["outcome"], "success");
    let want = json!({"workspace": "ws", "tree": "repos/a", "release": 3});
    for (tool, args) in mock.tool_calls() {
        if tool == "archives.deploy_status" {
            assert_eq!(args, want);
        }
    }
}

/// A copy of a release says so, in its report and in its marker, and names no
/// revision as what it holds: its fixes may be in none. An answer that names
/// no release is not what was asked for, and nothing is written.
#[tokio::test]
async fn materialize_writes_a_release_and_says_which() {
    let readme = b"# demo\n".to_vec();
    let sha = carbon_cli::seal::blob_hash(&readme);
    let entry =
        carbon_cli::seal::ManifestEntry::file("README.md", "100644", &sha, readme.len() as u64);
    let manifest = carbon_cli::seal::manifest_hash(std::slice::from_ref(&entry)).unwrap();
    let mock = Mock::builder()
        .tools(CARBON_TOOLS)
        .start(move |base, blobs| {
            let url = common::serve_blob_into(&blobs, &base, &sha, &readme);
            handler(move |_, args| {
                let mut e = serde_json::to_value(&entry).unwrap();
                e["url"] = json!(url);
                let mut v = json!({"tree_id": "t", "path": "repos/x", "base_revision_id": 41});
                v["manifest_sha256"] = json!(manifest);
                v["entries"] = json!([e]);
                if args["release"] == 3 {
                    v["release"] = json!({"number": 3, "status": "released"});
                }
                Reply::Json(v)
            })
        })
        .await;
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("out");
    let dir_s = dir.display().to_string();
    let mut args = argv("-w ws -t repos/x materialize --json --release");
    args.extend(["3", dir_s.as_str()]);
    let r = carbon(&mock.url, &args, &[]).await;
    assert_eq!(r.code, 0, "{}", r.stderr);
    let v: Value = serde_json::from_str(&r.stdout).unwrap();
    assert_eq!(v["release"], json!({"number": 3, "status": "released"}));
    assert_eq!(v["base_revision_id"], 41);
    assert!(v.get("revision_id").is_none(), "{}", r.stdout);
    let marker = std::fs::read_to_string(dir.join(".carbon/materialized.json")).unwrap();
    let marker: Value = serde_json::from_str(&marker).unwrap();
    assert_eq!(marker["release"], 3);
    assert_eq!(marker["revision_id"], Value::Null);
    assert_eq!(marker["lane"], Value::Null);

    let other = tmp.path().join("other");
    let other_s = other.display().to_string();
    let mut args = argv("-w ws -t repos/x materialize --release");
    args.extend(["4", other_s.as_str()]);
    let r = carbon(&mock.url, &args, &[]).await;
    assert_eq!(r.code, 1, "{}", r.stdout);
    assert!(r.stderr.contains("not release 4"), "{}", r.stderr);
    assert!(!other.exists());
}

/// `tree get` reads a release as `materialize` does, and its first line says
/// which release it is.
#[tokio::test]
async fn tree_get_reads_a_release_and_says_which() {
    let mock = Mock::builder()
        .tools(CARBON_TOOLS)
        .start(|_, _| {
            handler(|_, args| {
                let mut v = json!({"path": "repos/app", "manifest_sha256": "ab", "entries": []});
                if args["release"] == 3 {
                    v["release"] = json!({"number": 3, "status": "released"});
                    v["base_revision_id"] = json!(41);
                }
                Reply::Json(v)
            })
        })
        .await;
    let args = argv("-w ws tree get repos/app --release 3");
    let r = carbon(&mock.url, &args, &[]).await;
    assert_eq!(r.code, 0, "{}", r.stderr);
    let head = "repos/app release 3 (released) over revision 41 manifest ab";
    assert!(r.stdout.starts_with(head), "{}", r.stdout);
    let want = json!({"workspace": "ws", "path_or_id": "repos/app", "release": 3});
    assert_eq!(mock.tool_calls()[0].1, want);
    let args = argv("-w ws tree get repos/app --release 4");
    let r = carbon(&mock.url, &args, &[]).await;
    assert_eq!(r.code, 1, "{}", r.stdout);
    assert!(r.stderr.contains("not release 4"), "{}", r.stderr);
}

#[tokio::test]
async fn archive_prepares_approves_lists_and_runs_a_pending() {
    // carbon-scm ADR-0010 D8: a render or push an `.archive-rules` row gates
    // is prepared, approved (success or failure, with a note), listed, and
    // run once with --pending.
    let mock = Mock::builder()
        .tools(&[
            "archives.prepare",
            "archives.approve",
            "archives.pending",
            "archives.render",
            "archives.push",
        ])
        .start(|_, _| echo())
        .await;
    let id = "5b0c1f4e-7d1a-4c55-9f0e-2a7a3b1c9d10";
    let member = "0e1d2c3b-4a59-4687-9a8b-7c6d5e4f3a21";
    let runs: Vec<Vec<&str>> = vec![
        vec![
            "-w",
            "ws-9",
            "-t",
            "repos/app",
            "archive",
            "prepare",
            "render",
            "--cut",
            "v2",
        ],
        vec![
            "-w",
            "ws-9",
            "-t",
            "repos/app",
            "archive",
            "prepare",
            "push",
        ],
        vec!["-w", "ws-9", "archive", "approve", id],
        vec![
            "-w",
            "ws-9",
            "archive",
            "approve",
            id,
            "--failure",
            "--note",
            "not this one",
        ],
        vec![
            "-w",
            "ws-9",
            "archive",
            "pending",
            "--awaiting",
            member,
            "--state",
            "waiting",
        ],
        vec!["-w", "ws-9", "-t", "repos/app", "archive", "pending"],
        vec![
            "-w",
            "ws-9",
            "-t",
            "repos/app",
            "archive",
            "render",
            "--pending",
            id,
        ],
        vec![
            "-w",
            "ws-9",
            "-t",
            "repos/app",
            "archive",
            "push",
            "--pending",
            id,
        ],
    ];
    for args in &runs {
        let r = carbon(&mock.url, args, &[]).await;
        assert_eq!(r.code, 0, "{args:?}: {}", r.stderr);
    }
    let calls = mock.tool_calls();
    let tools: Vec<&str> = calls.iter().map(|(t, _)| t.as_str()).collect();
    assert_eq!(
        tools,
        vec![
            "archives.prepare",
            "archives.prepare",
            "archives.approve",
            "archives.approve",
            "archives.pending",
            "archives.pending",
            "archives.render",
            "archives.push"
        ]
    );
    assert_eq!(
        calls[0].1,
        json!({ "workspace": "ws-9", "tree": "repos/app", "action": "render", "cut": "v2" })
    );
    assert_eq!(
        calls[1].1,
        json!({ "workspace": "ws-9", "tree": "repos/app", "action": "push" })
    );
    assert_eq!(calls[2].1, json!({ "workspace": "ws-9", "pending": id }));
    assert_eq!(
        calls[3].1,
        json!({ "workspace": "ws-9", "pending": id, "conclusion": "failure", "note": "not this one" })
    );
    // Without a tree, every tree's pendings.
    assert_eq!(
        calls[4].1,
        json!({ "workspace": "ws-9", "awaiting": member, "state": "waiting" })
    );
    assert_eq!(
        calls[5].1,
        json!({ "workspace": "ws-9", "tree": "repos/app" })
    );
    assert_eq!(
        calls[6].1,
        json!({ "workspace": "ws-9", "tree": "repos/app", "pending": id })
    );
    assert_eq!(
        calls[7].1,
        json!({ "workspace": "ws-9", "tree": "repos/app", "pending": id })
    );
}

/// A pending runs what it is bound to: --pending with --cut, --revision or
/// --rewrite-history is refused before any call.
#[tokio::test]
async fn archive_pending_runs_alone() {
    let mock = Mock::builder()
        .tools(&["archives.render", "archives.push"])
        .start(|_, _| echo())
        .await;
    let id = "5b0c1f4e-7d1a-4c55-9f0e-2a7a3b1c9d10";
    for args in [
        vec![
            "-w",
            "ws-9",
            "-t",
            "repos/app",
            "archive",
            "render",
            "--pending",
            id,
            "--cut",
            "v2",
        ],
        vec![
            "-w",
            "ws-9",
            "-t",
            "repos/app",
            "archive",
            "render",
            "--pending",
            id,
            "--revision",
            "4",
        ],
        vec![
            "-w",
            "ws-9",
            "-t",
            "repos/app",
            "archive",
            "push",
            "--pending",
            id,
            "--rewrite-history",
            "--expect-remote-main",
            "0000000000000000000000000000000000000000",
        ],
    ] {
        let r = carbon(&mock.url, &args, &[]).await;
        assert_eq!(r.code, 2, "{args:?}: {}", r.stderr);
        assert!(
            r.stderr.contains("cannot be used with"),
            "{args:?}: {}",
            r.stderr
        );
    }
    assert!(mock.tool_calls().is_empty());
}

/// carbon-scm ADR-0010 D7 (zaru ITEM-901): a cut names itself and its
/// scope. `carbon cut` with no name is refused before any call, with the
/// sentence that says how; with one it always sends `scope: "workspace"`.
#[tokio::test]
async fn cut_names_itself_and_its_scope() {
    let mock = Mock::builder()
        .tools(&["snapshots.cut"])
        .start(|_, _| echo())
        .await;
    let id = "9312dc7f-2efc-4200-979d-9d05a12f3f3e";
    for args in [
        vec!["-w", "ws-9", "cut"],
        vec!["-w", "ws-9", "cut", "--candidate", id],
    ] {
        let r = carbon(&mock.url, &args, &[]).await;
        assert_ne!(r.code, 0, "{args:?}");
        assert!(
            r.stderr
                .contains("carbon cut names the cut it seals: carbon cut <NAME>"),
            "{}",
            r.stderr
        );
    }
    assert!(mock.tool_calls().is_empty());
    let r = carbon(&mock.url, &["-w", "ws-9", "cut", "v1"], &[]).await;
    assert_eq!(r.code, 0, "{}", r.stderr);
    let calls = mock.tool_calls();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].1["name"], "v1");
    assert_eq!(calls[0].1["scope"], "workspace");
}

/// Carbon MCP API 1.9.0, the Carbon SCM specification's 3.13: `carbon tree
/// fork` is one trees.fork call. The upstream's workspace defaults to the
/// workspace the call acts in.
#[tokio::test]
async fn tree_fork_is_one_trees_fork_call() {
    let mock = Mock::builder()
        .tools(&["trees.fork"])
        .start(|_, _| echo())
        .await;
    let runs: Vec<Vec<&str>> = vec![
        vec![
            "-w",
            "ws-9",
            "tree",
            "fork",
            "repos/carbon-cli",
            "--upstream-workspace",
            "carbon-scm",
            "--cut",
            "v1.9.0",
            "--into",
            "forks/carbon-cli",
            "--intent",
            "Fork the CLI",
            "--idempotency-key",
            "k-1",
        ],
        vec!["-w", "ws-9", "tree", "fork", "repos/app"],
    ];
    for args in &runs {
        let r = carbon(&mock.url, args, &[]).await;
        assert_eq!(r.code, 0, "{args:?}: {}", r.stderr);
    }
    let calls = mock.tool_calls();
    let tools: Vec<&str> = calls.iter().map(|(t, _)| t.as_str()).collect();
    assert_eq!(tools, vec!["trees.fork"; 2]);
    assert_eq!(
        calls[0].1,
        json!({
            "workspace": "ws-9",
            "tree": "repos/carbon-cli",
            "upstream_workspace": "carbon-scm",
            "at": "v1.9.0",
            "path": "forks/carbon-cli",
            "intent": "Fork the CLI",
            "idempotency_key": "k-1"
        })
    );
    assert_eq!(
        calls[1].1,
        json!({ "workspace": "ws-9", "tree": "repos/app", "upstream_workspace": "ws-9" })
    );
}

/// Carbon MCP API 1.9.0: `carbon tree sync` is one trees.sync_from_upstream
/// call on the fork (default --tree), and prints the sync lane.
#[tokio::test]
async fn tree_sync_opens_the_sync_lane_and_prints_it() {
    let mock = Mock::builder()
        .tools(&["trees.sync_from_upstream"])
        .start(|_, _| {
            handler(|_, _| {
                Reply::Json(json!({
                    "lane_id": "l-1",
                    "label": "sync/v2",
                    "patch_id": "p-1",
                    "from_revision_id": 12,
                    "to_revision_id": 40,
                    "cut": "v2",
                    "entries_changed": 7
                }))
            })
        })
        .await;
    let none = carbon(&mock.url, &["-w", "ws-9", "tree", "sync"], &[]).await;
    assert_ne!(none.code, 0, "a sync needs a tree");
    assert!(mock.tool_calls().is_empty());
    let r = carbon(
        &mock.url,
        &["-w", "ws-9", "--tree", "forks/app", "tree", "sync"],
        &[],
    )
    .await;
    assert_eq!(r.code, 0, "{}", r.stderr);
    assert_eq!(
        r.stdout,
        "lane: sync/v2\nfrom_revision_id: 12\nto_revision_id: 40\ncut: v2\nentries_changed: 7\n"
    );
    let r = carbon(
        &mock.url,
        &[
            "-w",
            "ws-9",
            "tree",
            "sync",
            "forks/app",
            "--cut",
            "v2",
            "--label",
            "sync/v2",
            "--idempotency-key",
            "k-2",
            "--json",
        ],
        &[],
    )
    .await;
    assert_eq!(r.code, 0, "{}", r.stderr);
    let v: Value = serde_json::from_str(&r.stdout).unwrap();
    assert_eq!(v["entries_changed"], 7);
    let calls = mock.tool_calls();
    let tools: Vec<&str> = calls.iter().map(|(t, _)| t.as_str()).collect();
    assert_eq!(tools, vec!["trees.sync_from_upstream"; 2]);
    assert_eq!(
        calls[0].1,
        json!({ "workspace": "ws-9", "tree": "forks/app" })
    );
    assert_eq!(
        calls[1].1,
        json!({
            "workspace": "ws-9",
            "tree": "forks/app",
            "cut": "v2",
            "label": "sync/v2",
            "idempotency_key": "k-2"
        })
    );
}

/// Carbon MCP API 1.8.0 and 1.9.0: `carbon clearance request` is one
/// clearances.request call; with --upstream it asks on a fork's upstream,
/// and again pushes the lane's change, with no title.
#[tokio::test]
async fn clearance_request_asks_here_or_upstream() {
    let mock = Mock::builder()
        .tools(&["clearances.request"])
        .start(|_, _| echo())
        .await;
    let runs: Vec<Vec<&str>> = vec![
        vec![
            "-w",
            "ws-9",
            "clearance",
            "request",
            "fix/x",
            "--title",
            "Fix x",
            "--description",
            "Why",
            "--reviewer",
            "u-1",
            "--reviewer",
            "u-2",
            "--idempotency-key",
            "k-3",
        ],
        vec!["-w", "ws-9", "clearance", "request", "fix/x", "--upstream"],
    ];
    for args in &runs {
        let r = carbon(&mock.url, args, &[]).await;
        assert_eq!(r.code, 0, "{args:?}: {}", r.stderr);
    }
    let refused = carbon(
        &mock.url,
        &["-w", "ws-9", "clearance", "request", "fix/x"],
        &[],
    )
    .await;
    assert_ne!(refused.code, 0, "a request on its own lane needs a title");
    let calls = mock.tool_calls();
    let tools: Vec<&str> = calls.iter().map(|(t, _)| t.as_str()).collect();
    assert_eq!(tools, vec!["clearances.request"; 2]);
    assert_eq!(
        calls[0].1,
        json!({
            "workspace": "ws-9",
            "lane": "fix/x",
            "title": "Fix x",
            "description": "Why",
            "reviewers": ["u-1", "u-2"],
            "idempotency_key": "k-3"
        })
    );
    assert_eq!(
        calls[1].1,
        json!({ "workspace": "ws-9", "lane": "fix/x", "upstream": true })
    );
}

#[tokio::test]
async fn auth_login_note_is_for_a_browser_sign_in_only() {
    let mock = Mock::builder().start(|_, _| echo()).await;
    let out = carbon(
        &mock.url,
        &["auth", "login", "--with-token", "--note", "x"],
        &[],
    )
    .await;
    assert_ne!(out.code, 0);
    assert!(
        out.stderr.contains("--note") && out.stderr.contains("--with-token"),
        "{}",
        out.stderr
    );
}

/// Carbon MCP API 1.15.0, Carbon SCM R5.37b: `carbon lane land --override`
/// is lanes.land's `override`, a workspace admin's waiver of landing rule
/// rows (by line, `trunk_clearance`, `fork_clearance` or `all`), with the
/// reason --override-reason gives.
#[tokio::test]
async fn lane_land_override_waives_rows_with_a_reason() {
    let mock = echo_server().await;
    let r = carbon(
        &mock.url,
        &[
            "-w",
            "ws",
            "lane",
            "land",
            "feat/x",
            "--intent",
            "ship",
            "--dry-run",
            "--override",
            "3",
            "--override",
            "trunk_clearance",
            "--override-reason",
            "gate runner down; reviewed by hand",
        ],
        &[],
    )
    .await;
    assert_eq!(r.code, 0, "{}", r.stderr);
    let calls = mock.tool_calls();
    let land = &calls.iter().find(|(t, _)| t == "lanes.land").unwrap().1;
    assert_eq!(
        land["override"],
        json!({"rows": [3, "trunk_clearance"], "reason": "gate runner down; reviewed by hand"})
    );
    assert_eq!(land["dry_run"], true);

    let all = carbon(
        &mock.url,
        &[
            "-w",
            "ws",
            "lane",
            "land",
            "feat/x",
            "--intent",
            "ship",
            "--override",
            "all",
            "--override-reason",
            "malformed rules",
        ],
        &[],
    )
    .await;
    assert_eq!(all.code, 0, "{}", all.stderr);
    let calls = mock.tool_calls();
    let land = &calls.iter().rfind(|(t, _)| t == "lanes.land").unwrap().1;
    assert_eq!(land["override"]["rows"], json!(["all"]));

    // A waiver without its reason is refused before any call.
    let before = mock.tool_calls().len();
    let bare = carbon(
        &mock.url,
        &[
            "-w",
            "ws",
            "lane",
            "land",
            "feat/x",
            "--intent",
            "ship",
            "--override",
            "3",
        ],
        &[],
    )
    .await;
    assert_eq!(bare.code, 2, "{}", bare.stderr);
    assert!(bare.stderr.contains("--override-reason"), "{}", bare.stderr);
    assert_eq!(mock.tool_calls().len(), before);
}

/// Run the binary with the OS keychain reached through `bus`, no token in
/// the environment, and a config directory of its own; killed after 30 s so
/// a hang fails the test rather than holding it.
#[cfg(target_os = "linux")]
fn carbon_on_bus(
    server: &str,
    bus: &str,
    config_dir: &Path,
    args: &[&str],
    extra_env: &[(&str, &str)],
    stdin: &str,
) -> (Option<i32>, String, std::time::Duration) {
    use std::io::Write as _;
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_carbon"));
    cmd.args(args)
        .env_remove("CARBON_TOKEN")
        .env_remove("CARBON_KEYRING")
        .env_remove("CARBON_WORKSPACE")
        .env_remove("CARBON_PROFILE")
        .env("CARBON_SERVER", server)
        .env("DBUS_SESSION_BUS_ADDRESS", bus)
        .env("CARBON_CONFIG", config_dir.join("config.toml"))
        .env("CARBON_CACHE_DIR", fresh_cache_dir())
        .env("CARBON_SITE_URL", "http://127.0.0.1:9")
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped());
    for (k, v) in extra_env {
        cmd.env(k, v);
    }
    let started = std::time::Instant::now();
    let mut child = cmd.spawn().unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(stdin.as_bytes())
        .unwrap();
    loop {
        if let Some(status) = child.try_wait().unwrap() {
            let mut err = String::new();
            use std::io::Read as _;
            child
                .stderr
                .take()
                .unwrap()
                .read_to_string(&mut err)
                .unwrap();
            return (status.code(), err, started.elapsed());
        }
        if started.elapsed() > std::time::Duration::from_secs(30) {
            let _ = child.kill();
            let _ = child.wait();
            return (None, "carbon hung".into(), started.elapsed());
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
}

/// A session bus that accepts every connection and never says a byte: an
/// OS keychain that never answers, as a locked keyring waiting on an unlock
/// prompt no one can answer does.
#[cfg(target_os = "linux")]
fn silent_bus(dir: &Path) -> String {
    let sock = dir.join("bus");
    let listener = std::os::unix::net::UnixListener::bind(&sock).unwrap();
    std::thread::spawn(move || {
        let mut held = Vec::new();
        for c in listener.incoming() {
            held.push(c);
        }
    });
    format!("unix:path={}", sock.display())
}

/// zaru ITEM-943: a keychain that never answers is bounded. The call exits
/// 1 within the bound, saying the keychain is locked or not answering and
/// how to unlock it, and no request leaves for want of the token.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn a_keychain_that_never_answers_exits_within_its_bound_naming_the_way_out() {
    let mock = echo_server().await;
    let dir = tempfile::tempdir().unwrap();
    let bus = silent_bus(dir.path());
    let (server, d) = (mock.url.clone(), dir.path().to_path_buf());
    let (code, stderr, took) = tokio::task::spawn_blocking(move || {
        carbon_on_bus(
            &server,
            &bus,
            &d,
            &["-w", "ws-9", "lane", "list"],
            &[("CARBON_KEYCHAIN_TIMEOUT", "1")],
            "",
        )
    })
    .await
    .unwrap();
    assert_eq!(code, Some(1), "{stderr}");
    assert!(
        took < std::time::Duration::from_secs(10),
        "{took:?}: {stderr}"
    );
    assert!(
        stderr.contains("the OS keychain did not answer within 1 s"),
        "{stderr}"
    );
    for way_out in ["locked", "Unlock it", "CARBON_TOKEN", "--token-stdin"] {
        assert!(stderr.contains(way_out), "{way_out}: {stderr}");
    }
    assert!(
        mock.requests().is_empty(),
        "no request leaves without the token"
    );
}

/// A materialized copy of lane `feat/x` of `repos/x` in workspace `ws`, at
/// composition `a…a` with manifest `b…b`: its root, and a folder inside it.
fn lane_copy(root: &Path) -> std::path::PathBuf {
    let copy = root.join("copy");
    std::fs::create_dir_all(copy.join(".carbon")).unwrap();
    std::fs::create_dir_all(copy.join("src")).unwrap();
    let marker = json!({
        "format": "carbon-materialized/1", "workspace": "ws", "tree": "repos/x",
        "tree_id": "t-1", "lane": "feat/x", "revision_id": 7, "snapshot": null,
        "partial": false, "path_prefix": null, "entries": {},
        "composition_hash": "a".repeat(64), "manifest_sha256": "b".repeat(64),
    });
    std::fs::write(copy.join(".carbon/materialized.json"), marker.to_string()).unwrap();
    copy.join("src")
}

/// A server whose lanes.land takes `expected_composition_hash` (Carbon MCP
/// API 3.4.0) and answers a landing of repos/x at manifest `landed`.
async fn landing_server(landed: &'static str) -> Mock {
    Mock::builder()
        .tools(CARBON_TOOLS)
        .schema(
            "lanes.land",
            scoped_schema(&["label", "intent", "dry_run", "expected_composition_hash"]),
        )
        .start(move |_, _| {
            handler(move |name: &str, args: &Value| match name {
                "lanes.land" if args.get("dry_run").is_none() => Reply::Json(json!({
                    "lane": args["label"], "changeset_id": "cs-1",
                    "composition_hash": "a".repeat(64),
                    "substrate": [{"kind": "tree", "entity_id": "t-1", "path": "repos/x",
                        "revision_id": 9, "manifest_sha256": landed.repeat(64)}],
                })),
                _ => Reply::Json(json!({"moved_count": 0, "would_land": true})),
            })
        })
        .await
}

fn land_args(calls: &[(String, Value)]) -> Value {
    calls
        .iter()
        .rfind(|(t, _)| t == "lanes.land")
        .unwrap()
        .1
        .clone()
}

/// carbon-scm ADR-0006 D8 (Update of 2026-12-20, zaru ITEM-993): `carbon lane
/// land` sends the composition hash the lane's materialized copy recorded, so
/// a lane or a trunk that changed after the copy was tested is refused, and
/// prints the manifest landed against the one tested.
#[tokio::test]
async fn lane_land_sends_the_composition_its_copy_recorded() {
    let mock = landing_server("b").await;
    let tmp = tempfile::tempdir().unwrap();
    let inside = lane_copy(tmp.path());
    let r = carbon_in(
        &mock.url,
        Some(&inside),
        &["-w", "ws", "lane", "land", "feat/x", "--intent", "ship"],
        &[],
    )
    .await;
    assert_eq!(r.code, 0, "{}", r.stderr);
    assert_eq!(
        land_args(&mock.tool_calls())["expected_composition_hash"],
        "a".repeat(64)
    );
    assert!(
        r.stderr.contains(&format!(
            "repos/x: landed manifest {}, the one tested",
            "b".repeat(64)
        )),
        "{}",
        r.stderr
    );

    // The landed tree is not the one tested: said, though the land stands.
    let other = landing_server("d").await;
    let r = carbon_in(
        &other.url,
        Some(&inside),
        &["-w", "ws", "lane", "land", "feat/x", "--intent", "ship"],
        &[],
    )
    .await;
    assert_eq!(r.code, 0, "{}", r.stderr);
    assert!(
        r.stderr.contains(&format!(
            "repos/x: landed manifest {}, not the {} tested",
            "d".repeat(64),
            "b".repeat(64)
        )),
        "{}",
        r.stderr
    );
}

/// The same: `--expect` names the hash, wherever the command runs;
/// `--no-expect` sends none and says so; a copy of another lane, or none,
/// gives none and says the landing is not checked.
#[tokio::test]
async fn lane_land_expect_and_no_expect() {
    let mock = landing_server("b").await;
    let tmp = tempfile::tempdir().unwrap();
    let inside = lane_copy(tmp.path());
    let c = "c".repeat(64);

    let r = carbon_in(
        &mock.url,
        Some(tmp.path()),
        &[
            "-w",
            "ws",
            "lane",
            "land",
            "feat/x",
            "--intent",
            "ship",
            "--dry-run",
            "--expect",
            &c,
        ],
        &[],
    )
    .await;
    assert_eq!(r.code, 0, "{}", r.stderr);
    assert_eq!(
        land_args(&mock.tool_calls())["expected_composition_hash"],
        c
    );

    let r = carbon_in(
        &mock.url,
        Some(&inside),
        &[
            "-w",
            "ws",
            "lane",
            "land",
            "feat/x",
            "--intent",
            "ship",
            "--dry-run",
            "--no-expect",
        ],
        &[],
    )
    .await;
    assert_eq!(r.code, 0, "{}", r.stderr);
    assert!(
        land_args(&mock.tool_calls())
            .get("expected_composition_hash")
            .is_none()
    );
    assert!(
        r.stderr.contains("--no-expect: the landing is not checked"),
        "{}",
        r.stderr
    );

    for (cwd, label) in [(inside.as_path(), "feat/y"), (tmp.path(), "feat/x")] {
        let r = carbon_in(
            &mock.url,
            Some(cwd),
            &[
                "-w",
                "ws",
                "lane",
                "land",
                label,
                "--intent",
                "ship",
                "--dry-run",
            ],
            &[],
        )
        .await;
        assert_eq!(r.code, 0, "{}", r.stderr);
        assert!(
            land_args(&mock.tool_calls())
                .get("expected_composition_hash")
                .is_none()
        );
        assert!(
            r.stderr.contains(&format!(
                "no materialized copy of lane {label} here records its composition"
            )),
            "{}",
            r.stderr
        );
    }

    // --expect and --no-expect together are refused before any call.
    let before = mock.tool_calls().len();
    let r = carbon_in(
        &mock.url,
        Some(&inside),
        &[
            "-w",
            "ws",
            "lane",
            "land",
            "feat/x",
            "--intent",
            "ship",
            "--expect",
            &c,
            "--no-expect",
        ],
        &[],
    )
    .await;
    assert_ne!(r.code, 0);
    assert_eq!(mock.tool_calls().len(), before);
}

/// The same: a server from before Carbon MCP API 3.4.0 does not take the
/// hash, so it is not sent, and the CLI says the landing is not checked.
#[tokio::test]
async fn lane_land_does_not_send_the_hash_to_a_server_that_does_not_take_it() {
    let mock = echo_server().await;
    let tmp = tempfile::tempdir().unwrap();
    let inside = lane_copy(tmp.path());
    let r = carbon_in(
        &mock.url,
        Some(&inside),
        &[
            "-w",
            "ws",
            "lane",
            "land",
            "feat/x",
            "--intent",
            "ship",
            "--dry-run",
        ],
        &[],
    )
    .await;
    assert_eq!(r.code, 0, "{}", r.stderr);
    assert!(
        land_args(&mock.tool_calls())
            .get("expected_composition_hash")
            .is_none()
    );
    assert!(
        r.stderr
            .contains("the server does not take expected_composition_hash"),
        "{}",
        r.stderr
    );
}

/// carbon-scm ITEM-1: `carbon lane resolve` answers one conflicting tree
/// patch as lanes.resolve takes it. Substitutions, upserts (each stored as a
/// blob first), removals and drop_entries go in command-line order, with the
/// trunk revision the resolution was computed from and its note.
#[tokio::test]
async fn lane_resolve_sends_a_tree_resolution() {
    let mut tools = CARBON_TOOLS.to_vec();
    tools.push("lanes.resolve");
    let mock = Mock::builder()
        .tools(&tools)
        .start(|_, _| {
            handler(|name, args| match name {
                "blobs.put" => Reply::Json(json!({"sha256": args["sha256"]})),
                _ => Reply::Json(json!({"tool": name, "arguments": args})),
            })
        })
        .await;
    let tmp = tempfile::tempdir().unwrap();
    let file = tmp.path().join("b.txt");
    std::fs::write(&file, "resolved\n").unwrap();
    let upsert = format!("docs/b.txt=@{}", file.display());
    let patch = "6f1c2f0e-6b1e-4c39-9a51-3a0f5f0f2a11";
    let r = carbon(
        &mock.url,
        &[
            "-w",
            "ws",
            "--json",
            "lane",
            "resolve",
            patch,
            "--computed-against",
            "8188",
            "--note",
            "keep both",
            "--replace",
            "src/lib.rs",
            "--old",
            "fn x",
            "--new",
            "fn y",
            "--upsert",
            &upsert,
            "--mode",
            "docs/b.txt=100755",
            "--remove",
            "old.txt",
            "--drop",
            "scratch.txt",
            "--idempotency-key",
            "k1",
        ],
        &[],
    )
    .await;
    assert_eq!(r.code, 0, "{}", r.stderr);
    let calls = mock.tool_calls();
    let sha = carbon_cli::seal::sha256_hex(b"resolved\n");
    assert_eq!(calls[0].0, "blobs.put");
    assert_eq!(calls[0].1["sha256"], sha.as_str());
    let (tool, sent) = calls.last().unwrap();
    assert_eq!(tool, "lanes.resolve");
    assert_eq!(
        *sent,
        json!({
            "workspace": "ws",
            "patch_id": patch,
            "computed_against": 8188,
            "note": "keep both",
            "patches": [{"entry_path": "src/lib.rs", "old_string": "fn x", "new_string": "fn y"}],
            "upserts": [{"path": "docs/b.txt", "sha256": sha, "mode": "100755"}],
            "removals": ["old.txt"],
            "drop_entries": ["scratch.txt"],
            "idempotency_key": "k1",
        })
    );
}

/// carbon-scm ADR-0017 N4: `--replaces PATH=REASON` puts the reason on the
/// entry it names, an upsert or each substitution of that file, and on no
/// other. A path no --replace or --upsert writes and a reason D2 does not
/// name are refused before any call.
#[tokio::test]
async fn lane_resolve_says_why_an_entry_is_replaced_whole() {
    let mut tools = CARBON_TOOLS.to_vec();
    tools.push("lanes.resolve");
    let replaces = json!({"type": "string", "enum": ["generated", "vendored", "rewrite"]});
    let mock = Mock::builder()
        .tools(&tools)
        .schema(
            "lanes.resolve",
            json!({"type": "object", "properties": {
                "upserts": {"type": "array", "items": {"type": "object", "properties": {
                    "path": {"type": "string"}, "replaces": replaces
                }}},
                "patches": {"type": "array", "items": {"type": "object", "properties": {
                    "entry_path": {"type": "string"}, "replaces": replaces
                }}}
            }}),
        )
        .start(|_, _| {
            handler(|name, args| match name {
                "blobs.put" => Reply::Json(json!({"sha256": args["sha256"]})),
                _ => Reply::Json(json!({"tool": name, "arguments": args})),
            })
        })
        .await;
    let tmp = tempfile::tempdir().unwrap();
    let file = tmp.path().join("lock.json");
    std::fs::write(&file, "{}\n").unwrap();
    let lock = format!("lock.json=@{}", file.display());
    let new = format!("new.json=@{}", file.display());
    let base = [
        "-w",
        "ws",
        "lane",
        "resolve",
        "6f1c2f0e-6b1e-4c39-9a51-3a0f5f0f2a11",
        "--computed-against",
        "8188",
        "--note",
        "n",
        "--replace",
        "src/lib.rs",
        "--old",
        "fn x",
        "--new",
        "fn y",
        "--upsert",
        &lock,
        "--upsert",
        &new,
    ];

    let mut argv = base.to_vec();
    argv.extend([
        "--replaces",
        "lock.json=generated",
        "--replaces",
        "src/lib.rs=rewrite",
    ]);
    let r = carbon(&mock.url, &argv, &[]).await;
    assert_eq!(r.code, 0, "{}", r.stderr);
    let calls = mock.tool_calls();
    let (tool, sent) = calls.last().unwrap();
    assert_eq!(tool, "lanes.resolve");
    assert_eq!(sent["upserts"][0]["replaces"], "generated");
    assert!(sent["upserts"][1].get("replaces").is_none(), "{sent}");
    assert_eq!(sent["patches"][0]["replaces"], "rewrite");

    for (spec, says) in [
        ("other.json=generated", "--replaces other.json"),
        ("lock.json=because", "generated|vendored|rewrite"),
    ] {
        let mut argv = base.to_vec();
        argv.extend(["--replaces", spec]);
        let r = carbon(&mock.url, &argv, &[]).await;
        assert_ne!(r.code, 0, "{spec} was sent");
        assert!(r.stderr.contains(says), "{}", r.stderr);
        assert_eq!(mock.tool_calls().len(), calls.len(), "nothing more is sent");
    }
}

/// A server whose `lanes.resolve` declares no `replaces` would refuse the
/// field, so it is not sent it.
#[tokio::test]
async fn lane_resolve_sends_no_replaces_to_a_server_that_does_not_declare_it() {
    let mut tools = CARBON_TOOLS.to_vec();
    tools.push("lanes.resolve");
    let mock = Mock::builder().tools(&tools).start(|_, _| echo()).await;
    let r = carbon(
        &mock.url,
        &[
            "-w",
            "ws",
            "lane",
            "resolve",
            "6f1c2f0e-6b1e-4c39-9a51-3a0f5f0f2a11",
            "--computed-against",
            "8188",
            "--note",
            "n",
            "--replace",
            "src/lib.rs",
            "--old",
            "fn x",
            "--new",
            "fn y",
            "--replaces",
            "src/lib.rs=rewrite",
        ],
        &[],
    )
    .await;
    assert_eq!(r.code, 0, "{}", r.stderr);
    let calls = mock.tool_calls();
    let (_, sent) = calls.last().unwrap();
    assert!(sent["patches"][0].get("replaces").is_none(), "{sent}");
}

/// `--computed-against none` sends null, for a file the trunk held none of;
/// a resolution that names nothing is refused before any call.
#[tokio::test]
async fn lane_resolve_takes_none_and_refuses_an_empty_resolution() {
    let mut tools = CARBON_TOOLS.to_vec();
    tools.push("lanes.resolve");
    let mock = Mock::builder().tools(&tools).start(|_, _| echo()).await;
    let patch = "6f1c2f0e-6b1e-4c39-9a51-3a0f5f0f2a11";
    let r = carbon(
        &mock.url,
        &[
            "-w",
            "ws",
            "lane",
            "resolve",
            patch,
            "--computed-against",
            "none",
            "--note",
            "n",
            "--drop",
            "a.txt",
        ],
        &[],
    )
    .await;
    assert_eq!(r.code, 0, "{}", r.stderr);
    let calls = mock.tool_calls();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].1["computed_against"], Value::Null);
    assert_eq!(calls[0].1["drop_entries"], json!(["a.txt"]));

    let r = carbon(
        &mock.url,
        &[
            "-w",
            "ws",
            "lane",
            "resolve",
            patch,
            "--computed-against",
            "9",
            "--note",
            "n",
        ],
        &[],
    )
    .await;
    assert_ne!(r.code, 0);
    assert!(r.stderr.contains("names nothing"), "{}", r.stderr);
    assert_eq!(mock.tool_calls().len(), 1);
}

/// carbon-scm ITEM-20: lanes.resolve requires a note, so `--note` is
/// required: a resolution without one is a usage error and calls nothing.
#[tokio::test]
async fn lane_resolve_requires_a_note() {
    let mut tools = CARBON_TOOLS.to_vec();
    tools.push("lanes.resolve");
    let mock = Mock::builder().tools(&tools).start(|_, _| echo()).await;
    let r = carbon(
        &mock.url,
        &[
            "-w",
            "ws",
            "lane",
            "resolve",
            "6f1c2f0e-6b1e-4c39-9a51-3a0f5f0f2a11",
            "--computed-against",
            "9",
            "--drop",
            "a.txt",
        ],
        &[],
    )
    .await;
    assert_eq!(r.code, 2, "{}", r.stderr);
    assert!(r.stderr.contains("--note"), "{}", r.stderr);
    assert!(mock.tool_calls().is_empty());
}

// ------------------------------------------------ seats (Carbon SCM R8.3b to R8.3d, R13.25, R13.26)

/// A server that answers the two seat reads: coord under a person, and
/// worker-a under coord, retired when asked for.
async fn seats_server() -> Mock {
    let mut tools = CARBON_TOOLS.to_vec();
    tools.extend(["seats.list", "seats.get"]);
    Mock::builder()
        .tools(&tools)
        .start(move |_, _| {
            handler(move |name, args| {
                let coord = json!({
                    "id": "6f1c2a3b-0000-4000-8000-0000000000f7", "key": "SEAT-1", "label": "coord",
                    "state": "standing", "retired": false, "parent": null, "scope": "workspace",
                    "session_cap": 1, "live_sessions": 1, "brief": null
                });
                let worker = json!({
                    "id": "6f1c2a3b-0000-4000-8000-0000000000f6", "key": "SEAT-9", "label": "worker-a",
                    "state": "dropped", "retired": true,
                    "parent": {"id": "6f1c2a3b-0000-4000-8000-0000000000f7", "key": "SEAT-1", "label": "coord"},
                    "scope": "workspace", "session_cap": 1, "live_sessions": 0, "brief": null
                });
                match name {
                    "seats.list" => {
                        let retired = args["include_retired"] == json!(true);
                        let mine = args["children"] == json!(true) || args.get("parent").is_some();
                        let mut seats = Vec::new();
                        if !mine {
                            seats.push(coord.clone());
                        }
                        if retired {
                            seats.push(worker.clone());
                        }
                        let mut caps = json!({"seats_max": 50, "seats_counted": 1});
                        if mine {
                            caps["child_seats_max"] = json!(8);
                            caps["child_seats_counted"] = json!(0);
                        }
                        Reply::Json(json!({"seats": seats, "caps": caps}))
                    }
                    "seats.get" => Reply::Json(json!({"seat": worker})),
                    _ => Reply::Json(json!({"tool": name, "arguments": args})),
                }
            })
        })
        .await
}

#[tokio::test]
async fn seats_list_prints_a_line_a_seat_and_the_caps() {
    let mock = seats_server().await;
    let r = carbon(&mock.url, &["-w", "council", "seats", "list"], &[]).await;
    assert_eq!(r.code, 0, "{}", r.stderr);
    assert_eq!(
        mock.tool_calls(),
        vec![("seats.list".to_string(), json!({"workspace": "council"}))]
    );
    assert!(r.stdout.contains("SEAT-1"), "{}", r.stdout);
    let line = r.stdout.lines().find(|l| l.contains("SEAT-1")).unwrap();
    for want in ["coord", "standing", "person", "1/1"] {
        assert!(line.contains(want), "{want} in {line}");
    }
    assert!(!r.stdout.contains("worker-a"), "{}", r.stdout);
    assert!(r.stdout.contains("seats 1 of 50"), "{}", r.stdout);
}

#[tokio::test]
async fn seats_list_takes_include_retired_children_and_parent() {
    let mock = seats_server().await;
    let r = carbon(
        &mock.url,
        &[
            "-w",
            "council",
            "seats",
            "list",
            "--include-retired",
            "--children",
        ],
        &[],
    )
    .await;
    assert_eq!(r.code, 0, "{}", r.stderr);
    let line = r.stdout.lines().find(|l| l.contains("SEAT-9")).unwrap();
    for want in ["worker-a", "retired", "coord", "0/1"] {
        assert!(line.contains(want), "{want} in {line}");
    }
    assert!(r.stdout.contains("child seats 0 of 8"), "{}", r.stdout);
    let r2 = carbon(
        &mock.url,
        &[
            "-w", "council", "--json", "seats", "list", "--parent", "coord",
        ],
        &[],
    )
    .await;
    assert_eq!(r2.code, 0, "{}", r2.stderr);
    let out: Value = serde_json::from_str(&r2.stdout).unwrap();
    assert_eq!(out["caps"]["child_seats_max"], 8);
    assert_eq!(
        mock.tool_calls()
            .into_iter()
            .map(|(_, a)| a)
            .collect::<Vec<_>>(),
        vec![
            json!({"workspace": "council", "include_retired": true, "children": true}),
            json!({"workspace": "council", "parent": "coord"}),
        ]
    );
    // --children and --parent are one or the other.
    let r3 = carbon(
        &mock.url,
        &[
            "-w",
            "council",
            "seats",
            "list",
            "--children",
            "--parent",
            "coord",
        ],
        &[],
    )
    .await;
    assert_eq!(r3.code, 2, "{}", r3.stderr);
}

#[tokio::test]
async fn seats_get_reads_a_retired_seat_by_label() {
    let mock = seats_server().await;
    let r = carbon(
        &mock.url,
        &["-w", "council", "seats", "get", "worker-a"],
        &[],
    )
    .await;
    assert_eq!(r.code, 0, "{}", r.stderr);
    assert_eq!(
        mock.tool_calls(),
        vec![(
            "seats.get".to_string(),
            json!({"workspace": "council", "seat": "worker-a"})
        )]
    );
    for want in ["SEAT-9", "worker-a", "retired", "coord"] {
        assert!(r.stdout.contains(want), "{want} in {}", r.stdout);
    }
}

/// carbon-scm ITEM-44 (ADR-0014, lane checkpoints): red first is recorded
/// with no materialized copy. `carbon patch --checkpoint` names the patch it
/// stores as a checkpoint in the same trees.apply_patch call; `carbon lane
/// checkpoint` and `carbon lane uncheckpoint` are lanes.set_checkpoint and
/// lanes.unset_checkpoint; `carbon tree get --through` reads a lane through
/// a checkpoint, and refuses an answer that does not name it.
#[tokio::test]
async fn red_first_is_recorded_as_a_checkpoint_and_read_through_it() {
    let mock = Mock::builder()
        .tools(&[
            "trees.apply_patch",
            "trees.get",
            "lanes.set_checkpoint",
            "lanes.unset_checkpoint",
        ])
        .start(|_, _| {
            handler(|tool, args| {
                if tool != "trees.get" {
                    return Reply::Json(json!({"tool": tool, "arguments": args}));
                }
                // This server reads through checkpoints, except on the lane
                // x/old, where it answers the whole lane and names none.
                let through = match (args.get("lane"), args.get("through")) {
                    (Some(l), Some(t)) if l.as_str() != Some("x/old") => {
                        json!({"name": t, "sequence": 1})
                    }
                    _ => Value::Null,
                };
                Reply::Json(json!({
                    "path": "repos/x",
                    "revision_id": 7,
                    "manifest_sha256": "a".repeat(64),
                    "composition_hash": "c".repeat(64),
                    "through": through,
                    "entries": []
                }))
            })
        })
        .await;
    let tmp = tempfile::tempdir().unwrap();
    let runs: Vec<Vec<&str>> = vec![
        vec![
            "-w",
            "ws",
            "--tree",
            "repos/x",
            "patch",
            "--lane",
            "fix/x",
            "--intent",
            "test: the failing test first",
            "--replace",
            "tests/a.rs",
            "--old",
            "// tests",
            "--new",
            "#[test]\nfn a() {}",
            "--checkpoint",
            "red",
        ],
        vec![
            "-w",
            "ws",
            "lane",
            "checkpoint",
            "fix/x",
            "red",
            "--sequence",
            "1",
        ],
        vec!["-w", "ws", "lane", "uncheckpoint", "fix/x", "red"],
        vec![
            "-w",
            "ws",
            "tree",
            "get",
            "repos/x",
            "--lane",
            "fix/x",
            "--through",
            "red",
        ],
    ];
    for args in &runs {
        let r = carbon_in(&mock.url, Some(tmp.path()), args, &[]).await;
        assert_eq!(r.code, 0, "{args:?}: {}", r.stderr);
        if args.contains(&"--through") {
            assert!(r.stdout.contains("through red"), "{}", r.stdout);
        }
    }
    let calls = mock.tool_calls();
    let tools: Vec<&str> = calls.iter().map(|(t, _)| t.as_str()).collect();
    assert_eq!(
        tools,
        [
            "trees.apply_patch",
            "lanes.set_checkpoint",
            "lanes.unset_checkpoint",
            "trees.get"
        ]
    );
    assert_eq!(calls[0].1["lane"], "fix/x");
    assert_eq!(calls[0].1["checkpoint"], "red");
    assert_eq!(
        calls[1].1,
        json!({"workspace": "ws", "lane": "fix/x", "name": "red", "sequence": 1})
    );
    assert_eq!(
        calls[2].1,
        json!({"workspace": "ws", "lane": "fix/x", "name": "red"})
    );
    assert_eq!(
        calls[3].1,
        json!({"workspace": "ws", "path_or_id": "repos/x", "lane": "fix/x", "through": "red"})
    );

    // --through reads a lane: without --lane it is a usage error, sent nowhere.
    let bare = carbon(
        &mock.url,
        &["-w", "ws", "tree", "get", "repos/x", "--through", "red"],
        &[],
    )
    .await;
    assert_eq!(bare.code, 2, "{}", bare.stderr);
    // An answer that names no checkpoint is the whole lane, not the lane
    // through it, so it is refused rather than printed.
    let old = carbon(
        &mock.url,
        &[
            "-w",
            "ws",
            "tree",
            "get",
            "repos/x",
            "--lane",
            "x/old",
            "--through",
            "red",
        ],
        &[],
    )
    .await;
    assert_eq!(old.code, 1, "{}", old.stderr);
    assert!(
        old.stderr.contains("through checkpoint red"),
        "{}",
        old.stderr
    );
    assert_eq!(mock.tool_calls().len(), 5);
}
