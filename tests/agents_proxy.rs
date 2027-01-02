//! `carbon mcp proxy --agents` (Carbon Forge ADR-0249 D1, D3, D5): the real
//! binary between a stand-in harness and a stand-in server on 127.0.0.1.

mod common;

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use carbon_cli::seal::{ManifestEntry, blob_hash, manifest_hash};
use common::{Mock, Reply, TOKEN, handler, serve_blob_into};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt as _, AsyncReadExt as _, AsyncWriteExt as _, BufReader, Lines};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};

const LEAD: &str = "6f1c2a3b-0000-4000-8000-0000000000a1";
const HAND: &str = "6f1c2a3b-0000-4000-8000-0000000000a2";
/// The grant of a seat that holds one session at a time.
const SINGLE: &str = "6f1c2a3b-0000-4000-8000-0000000000a3";
const MAIN: &str = "";
const FIRST: [&str; 2] = ["--first", "cortex.ground"];
/// Further seats a person has a profile for, and their grants.
const SEATS: &[(&str, &str)] = &[
    ("north", "6f1c2a3b-0000-4000-8000-0000000000b1"),
    ("south", "6f1c2a3b-0000-4000-8000-0000000000b2"),
    ("north-hand", "6f1c2a3b-0000-4000-8000-0000000000b3"),
    ("south-hand", "6f1c2a3b-0000-4000-8000-0000000000b4"),
];
/// `stars.list_mine` is one that takes no workspace.
const TOOLS: &[&str] = &[
    "cortex.ground",
    "notices.ack",
    "lanes.get",
    "tokens.exchange",
    "tokens.renew",
    "me.set_current_workspace",
    "grants.use",
    "stars.list_mine",
    "lanes.land",
    "trees.apply_patch",
    "trees.materialize",
    "pipelines.runs",
    "pipelines.run",
    "lanes.approve",
    "snapshots.approve",
    "archives.approve",
    "clearances.review",
    "pipelines.resume",
    "clearances.comment",
    "imports.start_git",
    "archives.set_remote",
    "sites.publish",
    "blobs.put",
    "snapshots.materialize",
    "trees.get",
    "archives.render",
    "archives.push",
    "archives.deploy_status",
    "seats.release",
];
/// The tools that land code, approve it, have it pushed, make something public
/// or let a pipeline start, which may deploy; the program's own with them.
const LANDS: &[&str] = &[
    "lanes.land",
    "imports.start_git",
    "archives.set_remote",
    "sites.publish",
    "pipelines.run",
    "lanes.approve",
    "snapshots.approve",
    "archives.approve",
    "clearances.review",
    "pipelines.resume",
    "archives.render",
    "archives.push",
    "land",
    "publish",
];
/// Code in a tree: a file, a link to it, and links that lead out of the copy,
/// the last one by way of another link. And a file of the tree's own at the
/// path where a copy says what it is.
const FILES: &[(&str, &str)] = &[
    (".carbon/materialized.json", OF_THE_TREE),
    ("a/b/code.txt", "the code\n"),
];
const OF_THE_TREE: &str = r#"{"format": "carbon-materialized/1", "workspace": "w-5",
    "tree": "repos/x", "lane": "fix/x", "partial": false, "for_agents": true,
    "composition_hash": "eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee",
    "entries": {"a/b/code.txt": "eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee"}}"#;
const LINKS: &[(&str, &str)] = &[
    ("a/b/up", "../.."),
    ("a/far", "b/x/../../y"),
    ("near", "a/b/code.txt"),
    ("out", "../secret.txt"),
    ("root", "/etc/hostname"),
    ("through", "a/b/up/../secret.txt"),
];
const GROUNDING: &str = "THE WHOLE GROUNDING";
/// Claude Code ends the connection over one message longer than this.
const CUT_OFF: usize = 16 * 1024 * 1024;

/// A long text about `what`.
fn long(what: &str) -> String {
    format!("{what}. ").repeat(300)
}

/// Tokens the server no longer takes.
type Revoked = Arc<Mutex<Vec<String>>>;

/// A server whose exchanges answer `exch_1`, `exch_2` and so on, each good for
/// an hour, and whose `lanes.get` for the lane `none` is refused with data.
async fn server(revoked: Revoked) -> Mock {
    server_whose_tokens_last(3600, revoked).await
}

/// The same with a token's life in seconds. Where that is short, only the
/// first exchange succeeds. A lane `forbidden` is refused with a 403, and a
/// run has ended when it is looked at for the second time.
async fn server_whose_tokens_last(life: u64, revoked: Revoked) -> Mock {
    let takes = json!({"type": "object", "properties": {"workspace": {"type": "string"}}});
    let writes = json!({"type": "object", "properties": {
        "workspace": {"type": "string"}, "lane": {"type": "string"}}});
    let tokens: Vec<String> = (1..=9).map(|n| format!("exch_{n}")).collect();
    let tokens: Vec<&str> = tokens.iter().map(String::as_str).collect();
    let mut builder = Mock::builder()
        .tools(TOOLS)
        .accept(&tokens)
        .revoked(revoked)
        .schema("trees.apply_patch", writes);
    for tool in ["cortex.ground", "notices.ack", "lanes.get", "lanes.land"] {
        builder = builder.schema(tool, takes.clone());
    }
    builder
        .start(move |base, blobs| {
            let exchanged = AtomicUsize::new(0);
            let looks = AtomicUsize::new(0);
            let coded = AtomicUsize::new(0);
            // The label of the session open on the seat that holds one.
            let single: Mutex<Option<Value>> = Mutex::new(None);
            let mut entries: Vec<ManifestEntry> = Vec::new();
            for (mode, those) in [("100644", FILES), ("120000", LINKS)] {
                for (path, text) in those {
                    let (hash, size) = (blob_hash(text.as_bytes()), text.len() as u64);
                    entries.push(ManifestEntry::file(path, mode, &hash, size));
                    serve_blob_into(&blobs, &base, &hash, text.as_bytes());
                }
            }
            entries.sort_by(|a, b| a.path.as_bytes().cmp(b.path.as_bytes()));
            let manifest = manifest_hash(&entries).unwrap();
            let mut wire = serde_json::to_value(&entries).unwrap();
            for entry in wire.as_array_mut().unwrap() {
                let link = LINKS.iter().find(|(path, _)| entry["path"] == *path);
                match link {
                    Some((_, target)) => entry["target"] = json!(target),
                    None => {
                        let hash = entry["sha256"].as_str().unwrap();
                        entry["url"] = json!(format!("{base}/blob/{hash}"));
                    }
                }
            }
            handler(move |name, args| match name {
                "trees.materialize" => Reply::Rider(
                    json!({"tree_id": "t-1", "path": "repos/x", "manifest_sha256": manifest,
                        "revision_id": 7, "entries": wire, "next_offset": null,
                        "through": args.get("through").map(|name| json!({"name": name, "sequence": 1})),
                        "composition_hash": "c".repeat(64)}),
                    json!({"_notices": ["NOTE-2"]}),
                ),
                "blobs.put" => Reply::Json(json!({"sha256": args["sha256"]})),
                "snapshots.materialize" => Reply::Json(json!({
                    "snapshot_id": "snap-1", "next_offset": null,
                    "entries": [
                        {"kind": "tree", "entity_id": "t-1", "path": "repos/x"},
                        {"kind": "tree", "entity_id": "t-2", "path": "repos/y"},
                        {"kind": "tree", "entity_id": "t-3", "path": "repos/z"}
                    ]
                })),
                "trees.get" => {
                    let tree = args["path_or_id"].as_str().unwrap();
                    let name = tree.replace("repos/", "");
                    let remote = format!("https://github.com/o/{name}.git");
                    let mut entries = Vec::new();
                    if name == "x" {
                        let pin = "tree:w-5/repos/y@v1";
                        entries.push(json!({"path": "vendor/y", "mode": "160000", "ref": pin}));
                    }
                    Reply::Json(
                        json!({"archive_remote": {"host": "github", "remote": remote},
                        "entries": entries, "next_offset": null}),
                    )
                }
                "archives.deploy_status" => {
                    let job = json!({"state": "done", "pushed_sha": "0f".repeat(20)});
                    Reply::Json(json!({"runs": [], "push_job": job}))
                }
                "archives.push" if args["tree"] == "repos/z" => {
                    Reply::Error("the remote took none".into())
                }
                "pipelines.runs" => {
                    let has_ended = looks.fetch_add(1, Ordering::SeqCst) > 0;
                    let finished_at = has_ended.then_some("2026-12-26T10:00:00Z");
                    Reply::Json(json!({"runs": [
                        {"id": "run-9", "finished_at": null},
                        {"id": "run-1", "finished_at": finished_at, "conclusion": "success"}
                    ]}))
                }
                "lanes.get" if args["label"] == "huge" => Reply::Rider(
                    json!({"text": "x".repeat(CUT_OFF + 1)}),
                    json!({"_notices": ["NOTE-1"]}),
                ),
                "cortex.ground" if args["workspace"] == "w-huge" => {
                    Reply::Json(json!({"text": "x".repeat(CUT_OFF + 1)}))
                }
                "lanes.get" if args["label"] == "forbidden" => {
                    Reply::Http(403, "not from here".into())
                }
                // A list, from a harness that was not shown the argument and so
                // sent it as a text.
                "lanes.get" if args["fields"].is_string() => Reply::Rpc(
                    -32602,
                    "fields must be an array; got a string".into(),
                    json!({"fields": {"fields": "must be an array; got a string"}}),
                ),
                "lanes.get" if args["label"] == "marked" => Reply::Rider(
                    json!({"tool": name}),
                    json!({"schema_changed": {"tool": name, "hash": "ab"}}),
                ),
                "tokens.exchange" => {
                    if args["grant"] == SINGLE {
                        // As the specification has it (R8.12): the same label
                        // hands the session over, and another one is one more.
                        let mut open = single.lock().unwrap();
                        let other = open.as_ref().filter(|l| **l != args["session_label"]);
                        if let Some(label) = other.and_then(Value::as_str) {
                            let name = label.rsplit('/').next().unwrap();
                            return Reply::Rpc(
                                -32004,
                                format!("Seat worker is at its cap of 1 open session; one must end, or a person must raise the cap. Open now: worker · {name}, last call 2026-12-31T01:54:49.272Z."),
                                json!({"fields": {"seat": "session_cap"}}),
                            );
                        }
                        *open = Some(args["session_label"].clone());
                    }
                    let n = exchanged.fetch_add(1, Ordering::SeqCst) + 1;
                    if life < 60 && n > 1 {
                        return Reply::Error("the server is busy".into());
                    }
                    Reply::Json(json!({
                        "access_token": format!("exch_{n}"),
                        "token_type": "Bearer",
                        "expires_in": life,
                        "grant": {"id": args["grant"], "seat": "worker"},
                        "session": {"id": format!("s-{n}"), "label": args["session_label"]}
                    }))
                }
                "cortex.ground" if ["w-code", "w-code-2"].iter().any(|w| args["workspace"] == *w) => {
                    let n = coded.fetch_add(1, Ordering::SeqCst) + 1;
                    let code = json!({"grounding_code": format!("CODE-{n}")});
                    Reply::Meta(json!({"text": GROUNDING}), code)
                }
                "cortex.ground" if args["workspace"] == "w-broken" => {
                    Reply::Error("no such workspace".into())
                }
                "cortex.ground" => {
                    let workspace = args["workspace"].as_str().unwrap_or_default();
                    let changed = workspace == "w-changed";
                    let rules = if changed { "New rules" } else { "Rules" };
                    Reply::Json(json!({
                        "text": GROUNDING,
                        "rules": {"body": long(rules), "updated": "2026-12-21"},
                        "yours": {"body": long(workspace)},
                        "_notices": [long("A notice")],
                    }))
                }
                "seats.release" => {
                    // The profile of that seat names no workspace, the main one does.
                    if args["workspace"].is_null() {
                        *single.lock().unwrap() = None;
                    }
                    Reply::Json(json!({"released": true}))
                }
                "lanes.get" if args["label"] == "none" => Reply::Rpc(
                    -32003,
                    "No lane `none`.".into(),
                    json!({"fields": {"label": "unknown"}}),
                ),
                "items.claim" if args["item"] == "older" && args.get("answer").is_some() => {
                    Reply::Rpc(
                        -32602,
                        "items.claim takes no `answer`.".into(),
                        json!({"fields": {"answer": "Not a declared argument."}}),
                    )
                }
                _ => Reply::Rider(json!({"tool": name}), json!({"_notices": ["NOTE-1"]})),
            })
        })
        .await
}

/// The harness: the program it started, and what it wrote.
struct Harness {
    child: Child,
    to: ChildStdin,
    from: Lines<BufReader<ChildStdout>>,
    /// Answers read while waiting for another.
    early: HashMap<u64, Value>,
    /// Every line the program wrote.
    wrote: String,
    /// What it said by itself.
    said: Vec<Value>,
    n: u64,
    /// The harness's own session, which its hooks name.
    session: &'static str,
}

impl Harness {
    fn start(dir: &Path, url: &str, args: &[&str]) -> Self {
        let config = dir.join("config.toml");
        let mut profiles = format!(
            "[profiles.lead]\nserver = \"{url}\"\nworkspace = \"w-home\"\ngrant = \"{LEAD}\"\n\
             [profiles.hand]\nserver = \"{url}\"\ngrant = \"{HAND}\"\n\
             [profiles.single]\nserver = \"{url}\"\ngrant = \"{SINGLE}\"\n\
             [profiles.person]\nserver = \"{url}\"\n"
        );
        for (name, grant) in SEATS {
            profiles += &format!("[profiles.{name}]\nserver = \"{url}\"\ngrant = \"{grant}\"\n");
        }
        std::fs::write(&config, profiles).unwrap();
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_carbon"));
        cmd.args(["--profile", "lead", "mcp", "proxy", "--agents"])
            .args(args);
        for k in [
            "CARBON_WORKSPACE",
            "CARBON_INSTANCE",
            "CARBON_PROFILE",
            "CARBON_SESSION",
            "CARBON_SERVER",
        ] {
            cmd.env_remove(k);
        }
        let mut child = cmd
            .env("CARBON_TOKEN", TOKEN)
            .env("CARBON_KEYRING", "file")
            .env("CARBON_TOKEN_DIR", dir.join("tokens"))
            .env("CARBON_SYSTEMD_CREDS", "off")
            .env("CARBON_CONFIG", &config)
            .env("CARBON_CACHE_DIR", dir.join("cache"))
            .env("CARBON_SITE_URL", "http://127.0.0.1:9")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        Self {
            to: child.stdin.take().unwrap(),
            from: BufReader::new(child.stdout.take().unwrap()).lines(),
            child,
            early: HashMap::new(),
            wrote: String::new(),
            said: Vec::new(),
            n: 0,
            session: "s-1",
        }
    }

    async fn write(&mut self, message: Value) {
        let line = format!("{message}\n");
        self.to.write_all(line.as_bytes()).await.unwrap();
        self.to.flush().await.unwrap();
    }

    /// Sends a request; answers its id.
    async fn send(&mut self, method: &str, params: Value) -> u64 {
        self.n += 1;
        let n = self.n;
        let message = json!({"jsonrpc": "2.0", "id": n, "method": method, "params": params});
        self.write(message).await;
        n
    }

    async fn answer(&mut self, n: u64) -> Value {
        loop {
            if let Some(answer) = self.early.remove(&n) {
                return answer;
            }
            self.read().await;
        }
    }

    /// Reads one line of the program.
    async fn read(&mut self) {
        let next = tokio::time::timeout(Duration::from_secs(20), self.from.next_line());
        let line = next.await.expect("an answer in time").unwrap();
        let line = line.expect("the program still runs");
        self.wrote.push_str(&line);
        let answer: Value = serde_json::from_str(&line).unwrap();
        // What the program says by itself has no id.
        match answer["id"].as_u64() {
            Some(id) => {
                self.early.insert(id, answer);
            }
            None => self.said.push(answer),
        }
    }

    /// Waits until the program says that its tools have changed.
    async fn is_told_of_tools(&mut self) {
        let news = "notifications/tools/list_changed";
        while !self.said.iter().any(|said| said["method"] == news) {
            self.read().await;
        }
    }

    async fn ask(&mut self, method: &str, params: Value) -> Value {
        let n = self.send(method, params).await;
        self.answer(n).await
    }

    /// What a hook of the harness calls: it comes without a call's id.
    async fn hook(&mut self, tool: &str, said: Value) -> Value {
        let params = json!({"name": tool, "arguments": said});
        self.ask("tools/call", params).await["result"].take()
    }

    /// A call of `agent`, which the hook has named; answers the call's number.
    async fn begin(&mut self, agent: &str, tool: &str, arguments: Value) -> u64 {
        let id = format!("toolu_{}", self.n);
        let kind = if agent == MAIN { "" } else { "Explore" };
        let said = json!({"id": id, "session": self.session, "agent": agent, "kind": kind, "input": arguments.to_string()});
        let named = self.hook("name_caller", said).await;
        assert_eq!(text(&named), "{}");
        let params =
            json!({"name": tool, "arguments": arguments, "_meta": {"claudecode/toolUseId": id}});
        self.send("tools/call", params).await
    }

    async fn call(&mut self, agent: &str, tool: &str, arguments: Value) -> Value {
        let n = self.begin(agent, tool, arguments).await;
        self.answer(n).await["result"].take()
    }

    /// `agent` reads a lane in `workspace`.
    async fn reads(&mut self, agent: &str, workspace: &str) -> Value {
        let lane = json!({"workspace": workspace, "label": "x"});
        self.call(agent, "lanes.get", lane).await
    }

    async fn compacted(&mut self, agent: &str) {
        let said = json!({"session": "s-1", "agent": agent, "kind": ""});
        assert_eq!(text(&self.hook("compacted", said).await), "{}");
    }

    /// The harness says that the helper `agent` has finished.
    async fn finished(&mut self, agent: &str) -> Value {
        let said = json!({"session": self.session, "agent": agent, "kind": "Explore"});
        self.hook("helper_ended", said).await
    }

    /// `agent` makes the copy `name` in `folder`; answers where it is.
    async fn copies(&mut self, agent: &str, folder: &str, name: &str) -> PathBuf {
        let tree = json!({"tree": "repos/x", "name": name, "workspace": "w-5"});
        told(&self.call(agent, "materialize", tree).await);
        Path::new(folder).join(name)
    }

    /// Ends the harness; answers all the program wrote, stderr with it.
    async fn end(mut self) -> String {
        drop(self.to);
        let mut errors = String::new();
        let mut stderr = self.child.stderr.take().unwrap();
        stderr.read_to_string(&mut errors).await.unwrap();
        let ended = tokio::time::timeout(Duration::from_secs(20), self.child.wait());
        assert!(ended.await.expect("it ends in time").unwrap().success());
        self.wrote + &errors
    }
}

/// The first text of a tool's answer.
fn text(answer: &Value) -> &str {
    answer["content"][0]["text"].as_str().unwrap_or_default()
}

fn is_refused(answer: &Value) -> bool {
    answer["isError"] == true
}

/// What one of the program's own tools answered.
fn told(answer: &Value) -> Value {
    assert!(!is_refused(answer), "{answer}");
    serde_json::from_str(text(answer)).unwrap()
}

/// Each call the server got of `tool`: the token it came with and its arguments.
fn calls(mock: &Mock, tool: &str) -> Vec<(String, Value)> {
    mock.requests()
        .into_iter()
        .filter(|r| r.method == "tools/call" && r.body["params"]["name"] == tool)
        .map(|r| {
            let token = r.headers["authorization"].replace("Bearer ", "");
            (token, r.body["params"]["arguments"].clone())
        })
        .collect()
}

/// What came beside the arguments of each call the server got of `tool`.
fn beside(mock: &Mock, tool: &str) -> Vec<Value> {
    mock.requests()
        .into_iter()
        .filter(|r| r.method == "tools/call" && r.body["params"]["name"] == tool)
        .map(|r| r.body["params"]["_meta"].clone())
        .collect()
}

fn files_in(dir: &Path) -> usize {
    std::fs::read_dir(dir).map_or(0, |entries| entries.count())
}

#[tokio::test(flavor = "multi_thread")]
async fn each_agent_has_a_session_of_its_own_and_its_token_is_written_nowhere() {
    let mock = server(Revoked::default()).await;
    let dir = tempfile::tempdir().unwrap();
    let mut h = Harness::start(dir.path(), &mock.url, &["--main", "", "--helpers", ""]);
    let version = json!({"protocolVersion": "2025-06-18"});
    let hello = h.ask("initialize", version).await;
    assert_eq!(hello["result"]["serverInfo"]["name"], "carbon");
    for agent in [MAIN, "a1", "a2", "a1", MAIN] {
        let answer = h.reads(agent, "w-5").await;
        assert!(!is_refused(&answer), "{answer}");
        // What the server adds to an answer reaches the agent.
        let beside = answer["content"][1]["text"].as_str().unwrap();
        assert!(beside.contains("NOTE-1"), "{answer}");
    }

    let used: Vec<String> = calls(&mock, "lanes.get")
        .into_iter()
        .map(|(token, _)| token)
        .collect();
    assert_eq!(used, ["exch_1", "exch_2", "exch_3", "exch_2", "exch_1"]);
    let exchanges = calls(&mock, "tokens.exchange");
    let labels: Vec<&str> = exchanges
        .iter()
        .map(|(_, args)| args["session_label"].as_str().unwrap())
        .collect();
    assert_eq!(labels.len(), 3, "{labels:?}");
    assert!(labels[0].starts_with("lead/main-"), "{labels:?}");
    assert!(labels[1].starts_with("lead/helper-"), "{labels:?}");
    assert!(labels[2].starts_with("lead/helper-"), "{labels:?}");
    assert_ne!(labels[1], labels[2]);
    for label in labels {
        let session = label.strip_prefix("lead/").unwrap();
        carbon_cli::auth::check_session(session).unwrap();
    }

    let wrote = h.end().await;
    assert!(
        !wrote.contains("exch_") && !wrote.contains(TOKEN),
        "{wrote}"
    );
    assert_eq!(files_in(&dir.path().join("tokens")), 0);
    // Only the name of the run is kept, for the next one to take over.
    let runs = dir.path().join("cache/agents");
    assert_eq!(files_in(&dir.path().join("cache")), 1);
    let kept: Vec<_> = std::fs::read_dir(runs).unwrap().flatten().collect();
    assert_eq!(kept.len(), 1, "{kept:?}");
    assert_eq!(kept[0].metadata().unwrap().len(), 0);
}

/// Of many agents started at once on one seat, some are refused because their
/// turn did not come in time. Each gets its session without calling again.
#[tokio::test(flavor = "multi_thread")]
async fn an_agents_first_call_waits_for_a_busy_seat() {
    let mock = server(Revoked::default()).await;
    let dir = tempfile::tempdir().unwrap();
    let mut h = Harness::start(dir.path(), &mock.url, &[]);
    for agent in [MAIN, "a1"] {
        mock.changes.seat_is_busy("tokens.exchange", 1);
        let answer = h.reads(agent, "w-5").await;
        assert!(!is_refused(&answer), "{answer}");
    }
    let exchanges = calls(&mock, "tokens.exchange");
    assert_eq!(exchanges.len(), 4, "{exchanges:?}");
    assert_eq!(exchanges[0], exchanges[1]);
    assert_eq!(exchanges[2], exchanges[3]);
    assert_ne!(exchanges[1], exchanges[2]);
}

/// A harness does not wait long for its tools. It is answered after the first
/// refusal, and told as soon as the tools can be had.
#[tokio::test(flavor = "multi_thread")]
async fn a_harness_is_not_kept_waiting_for_its_tools_by_a_busy_seat() {
    let mock = server(Revoked::default()).await;
    mock.changes.seat_is_busy("tokens.exchange", 1);
    let dir = tempfile::tempdir().unwrap();
    let mut h = Harness::start(dir.path(), &mock.url, &[]);
    let listed = h.ask("tools/list", json!({})).await;
    let tools = listed["result"]["tools"].as_array().unwrap();
    assert_eq!(tools.len(), 1, "{listed}");
    let said = tools[0]["description"].as_str().unwrap();
    assert!(said.contains(common::SEAT_BUSY), "{said}");
    assert_eq!(calls(&mock, "tokens.exchange").len(), 1);

    h.is_told_of_tools().await;
    let listed = h.ask("tools/list", json!({})).await;
    assert!(listed["result"]["tools"].as_array().unwrap().len() > 1);
}

/// A harness starts its programs anew when a person reloads its plugins, and
/// may kill the old one. On a seat that holds one session, nobody could work
/// until the dead one's lease had ended.
#[tokio::test(flavor = "multi_thread")]
async fn a_restarted_program_takes_over_from_its_dead_forerunner() {
    let mock = server(Revoked::default()).await;
    let dir = tempfile::tempdir().unwrap();
    let single = ["--main", "single"];
    for _ in 0..2 {
        let mut h = Harness::start(dir.path(), &mock.url, &single);
        let answer = h.reads(MAIN, "w-5").await;
        assert!(!is_refused(&answer), "{answer}");
        h.child.kill().await.unwrap();
    }
    let exchanges = calls(&mock, "tokens.exchange");
    assert_eq!(exchanges.len(), 2);
    let label = |n: usize| &exchanges[n].1["session_label"];
    assert_eq!(label(0), label(1));
    // It is the seat's own profile whose run is taken over, no other one's.
    let mut h = Harness::start(dir.path(), &mock.url, &[]);
    h.reads(MAIN, "w-5").await;
    let exchanges = calls(&mock, "tokens.exchange");
    let session = |n: usize| {
        let label = exchanges[n].1["session_label"].as_str().unwrap();
        label.split_once('/').unwrap().1.to_string()
    };
    assert_ne!(session(1), session(2));
}

/// Helpers may outlive the program. The next one must give each its own session
/// back, whichever of them calls first, and never that of another.
#[tokio::test(flavor = "multi_thread")]
async fn after_a_restart_a_helper_gets_its_own_session_back() {
    let mock = server(Revoked::default()).await;
    let dir = tempfile::tempdir().unwrap();
    for order in [["a1", "a2"], ["a2", "a1"]] {
        let mut h = Harness::start(dir.path(), &mock.url, &[]);
        for helper in order {
            let answer = h.reads(helper, "w-5").await;
            assert!(!is_refused(&answer), "{answer}");
        }
        h.child.kill().await.unwrap();
    }
    let exchanges = calls(&mock, "tokens.exchange");
    // Each run opens the main agent's session too, to ask for the tools in it.
    let helpers: Vec<&str> = exchanges
        .iter()
        .filter_map(|(_, sent)| sent["session_label"].as_str())
        .filter(|label| !label.starts_with("lead/main-"))
        .collect();
    let [a1, a2, later_a2, later_a1] = helpers[..] else {
        panic!("{exchanges:?}");
    };
    assert_ne!(a1, a2);
    assert_eq!([a1, a2], [later_a1, later_a2]);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_program_that_still_runs_is_not_taken_over() {
    let mock = server(Revoked::default()).await;
    let dir = tempfile::tempdir().unwrap();
    let single = ["--main", "single", "--first", "cortex.ground"];
    let mut first = Harness::start(dir.path(), &mock.url, &single);
    let ground = json!({"workspace": "w-5"});
    let answer = first.call(MAIN, "cortex.ground", ground.clone()).await;
    assert!(!is_refused(&answer), "{answer}");

    let mut second = Harness::start(dir.path(), &mock.url, &single);
    let listed = second.ask("tools/list", json!({})).await;
    let about = listed["result"]["tools"][0]["description"]
        .as_str()
        .unwrap();
    assert!(about.contains("at its cap of 1 open session"), "{about}");
    let answer = second.call(MAIN, "cortex.ground", ground).await;
    assert!(is_refused(&answer), "{answer}");
    assert!(text(&answer).contains("at its cap"), "{answer}");
    let answer = first.reads(MAIN, "w-5").await;
    assert!(!is_refused(&answer), "{answer}");

    // The next one takes over the run that held the seat, not the last one.
    first.child.kill().await.unwrap();
    second.child.kill().await.unwrap();
    let mut third = Harness::start(dir.path(), &mock.url, &["--main", "single"]);
    let answer = third.reads(MAIN, "w-5").await;
    assert!(!is_refused(&answer), "{answer}");
}

/// How the main agent's seat is served where it holds one session.
const ON_SINGLE: [&str; 6] = [
    "--main",
    "single",
    "--release",
    "seats.release",
    "--first",
    "cortex.ground",
];

/// The names of the tools in an answer to `tools/list`.
fn names(listed: &Value) -> Vec<&str> {
    let tools = listed["result"]["tools"].as_array().expect("a list");
    tools.iter().filter_map(|t| t["name"].as_str()).collect()
}

/// A harness may start two programs when a person reloads its plugins, ask both
/// for their tools, and give all calls to one. The other one runs on.
#[tokio::test(flavor = "multi_thread")]
async fn a_program_that_only_listed_its_tools_keeps_no_seat() {
    let mock = server(Revoked::default()).await;
    let dir = tempfile::tempdir().unwrap();
    let mut idle = Harness::start(dir.path(), &mock.url, &ON_SINGLE);
    let listed = idle.ask("tools/list", json!({})).await;
    assert!(names(&listed).contains(&"lanes.get"), "{listed}");

    let mut used = Harness::start(dir.path(), &mock.url, &ON_SINGLE);
    let listed = used.ask("tools/list", json!({})).await;
    assert!(names(&listed).contains(&"lanes.get"), "{listed}");
    let ground = json!({"workspace": "w-5"});
    let answer = used.call(MAIN, "cortex.ground", ground).await;
    assert!(!is_refused(&answer), "{answer}");
    // Once an agent works in it, a list asked for again does not end it.
    let ended = calls(&mock, "seats.release").len();
    used.ask("tools/list", json!({})).await;
    let answer = used.reads(MAIN, "w-5").await;
    assert!(!is_refused(&answer), "{answer}");
    assert_eq!(calls(&mock, "seats.release").len(), ended);
    assert!(idle.child.try_wait().unwrap().is_none());
}

/// A harness may start the new program while the old one is still ending, and
/// kill that one before it has given its seats back.
#[tokio::test(flavor = "multi_thread")]
async fn a_program_started_too_early_offers_all_tools_once_the_old_one_is_gone() {
    let mock = server(Revoked::default()).await;
    let dir = tempfile::tempdir().unwrap();
    let ground = json!({"workspace": "w-5"});
    let mut old = Harness::start(dir.path(), &mock.url, &ON_SINGLE);
    let answer = old.call(MAIN, "cortex.ground", ground.clone()).await;
    assert!(!is_refused(&answer), "{answer}");

    let mut new = Harness::start(dir.path(), &mock.url, &ON_SINGLE);
    let listed = new.ask("tools/list", json!({})).await;
    assert_eq!(names(&listed), ["cortex.ground"]);
    // The person reads the whole command, with the session that is open.
    let exchanges = calls(&mock, "tokens.exchange");
    let label = exchanges[0].1["session_label"].as_str().unwrap();
    let session = label.split_once('/').unwrap().1;
    let command = format!(
        "carbon -w <workspace> --profile single --session {session} call seats.release '{{\"seat\": \"worker\", \"reason\": \"handoff\"}}'"
    );
    let tool = &listed["result"]["tools"][0];
    let about = tool["description"].as_str().unwrap();
    let (before, _) = about.split_once(&command).expect(about);
    // An agent can't know whether that session is still in use.
    assert!(before.contains("do not run"), "{about}");
    assert!(before.contains("Give it to the person"), "{about}");

    old.child.kill().await.unwrap();
    // Nobody calls anything: the program says by itself that it has the tools.
    new.is_told_of_tools().await;
    let listed = new.ask("tools/list", json!({})).await;
    assert!(names(&listed).contains(&"lanes.get"), "{listed}");
    let answer = new.call(MAIN, "cortex.ground", ground).await;
    assert!(!is_refused(&answer), "{answer}");
}

/// The same where the agent calls at once, on the protocol whose harness has to
/// subscribe before it is told anything.
#[tokio::test(flavor = "multi_thread")]
async fn a_harness_that_subscribed_is_told_of_the_tools() {
    let mock = server(Revoked::default()).await;
    let dir = tempfile::tempdir().unwrap();
    let ground = json!({"workspace": "w-5"});
    let mut old = Harness::start(dir.path(), &mock.url, &ON_SINGLE);
    old.call(MAIN, "cortex.ground", ground.clone()).await;

    let newest = json!({"io.modelcontextprotocol/protocolVersion": "2026-07-28"});
    let mut new = Harness::start(dir.path(), &mock.url, &ON_SINGLE);
    let found = new.ask("server/discover", json!({"_meta": newest})).await;
    let tools = &found["result"]["capabilities"]["tools"];
    assert_eq!(tools["listChanged"], true, "{found}");
    let listed = new.ask("tools/list", json!({"_meta": newest})).await;
    assert_eq!(names(&listed), ["cortex.ground"]);
    let wants = json!({"_meta": newest, "notifications": {
        "toolsListChanged": true, "promptsListChanged": true}});
    let stream = new.send("subscriptions/listen", wants).await;

    old.child.kill().await.unwrap();
    let answer = new.call(MAIN, "cortex.ground", ground).await;
    assert!(!is_refused(&answer), "{answer}");
    let said: Vec<&Value> = new.said.iter().collect();
    let of = json!({"io.modelcontextprotocol/subscriptionId": stream});
    let taken = json!({"jsonrpc": "2.0", "method": "notifications/subscriptions/acknowledged",
        "params": {"_meta": of, "notifications": {"toolsListChanged": true}}});
    let news = json!({"jsonrpc": "2.0", "method": "notifications/tools/list_changed",
        "params": {"_meta": of}});
    assert_eq!(said, [&taken, &news]);
    // The request stays open as long as the harness listens.
    assert!(!new.early.contains_key(&stream));
}

/// A program that got a name of its own, because the old one still ran, gives
/// each helper its session back all the same, and never that of another.
#[tokio::test(flavor = "multi_thread")]
async fn a_helper_goes_on_on_a_seat_the_old_program_left_open() {
    let mock = server(Revoked::default()).await;
    let dir = tempfile::tempdir().unwrap();
    let helpers = ["--helpers", "single"];
    let mut old = Harness::start(dir.path(), &mock.url, &helpers);
    let answer = old.reads("a1", "w-5").await;
    assert!(!is_refused(&answer), "{answer}");
    let mut new = Harness::start(dir.path(), &mock.url, &helpers);
    let answer = new.reads(MAIN, "w-5").await;
    assert!(!is_refused(&answer), "{answer}");
    let answer = new.reads("a1", "w-5").await;
    assert!(is_refused(&answer), "the old program runs: {answer}");

    old.child.kill().await.unwrap();
    let answer = new.reads("a2", "w-5").await;
    assert!(is_refused(&answer), "it is another's session: {answer}");
    let answer = new.reads("a1", "w-5").await;
    assert!(!is_refused(&answer), "{answer}");
    let exchanges = calls(&mock, "tokens.exchange");
    let of_the_seat: Vec<&Value> = exchanges
        .iter()
        .filter(|(_, sent)| sent["grant"] == SINGLE)
        .map(|(_, sent)| &sent["session_label"])
        .collect();
    assert_eq!(of_the_seat.first(), of_the_seat.last());
}

/// Of two new programs the unused one may have started after the old one was
/// killed, and so have got its name. The one in use needs that name.
#[tokio::test(flavor = "multi_thread")]
async fn a_program_that_only_listed_its_tools_keeps_no_helper_from_its_session() {
    let mock = server(Revoked::default()).await;
    let dir = tempfile::tempdir().unwrap();
    let args = ["--helpers", "single", "--release", "seats.release"];
    let mut old = Harness::start(dir.path(), &mock.url, &args);
    let answer = old.reads("a1", "w-5").await;
    assert!(!is_refused(&answer), "{answer}");
    let mut used = Harness::start(dir.path(), &mock.url, &args);
    // It has its name once it answers.
    used.ask("initialize", json!({})).await;
    old.child.kill().await.unwrap();

    let mut idle = Harness::start(dir.path(), &mock.url, &args);
    let listed = idle.ask("tools/list", json!({})).await;
    assert!(names(&listed).contains(&"lanes.get"), "{listed}");
    let answer = used.reads("a1", "w-5").await;
    assert!(!is_refused(&answer), "{answer}");
    assert!(idle.child.try_wait().unwrap().is_none());
    let exchanges = calls(&mock, "tokens.exchange");
    let of_the_seat: Vec<&Value> = exchanges
        .iter()
        .filter(|(_, sent)| sent["grant"] == SINGLE)
        .map(|(_, sent)| &sent["session_label"])
        .collect();
    assert_eq!(of_the_seat.first(), of_the_seat.last());
}

/// The tokens with which sessions of helpers were ended. The main agent's
/// profile names a workspace, those of the helpers' seats name none.
fn helpers_ended(mock: &Mock) -> Vec<String> {
    let back = json!({"seat": "worker", "reason": "handoff"});
    calls(mock, "seats.release")
        .into_iter()
        .filter(|(_, sent)| *sent == back)
        .map(|(token, _)| token)
        .collect()
}

/// A seat holds so many sessions and no more. A helper that has finished kept
/// its own until the lease ended, and the next helper was refused.
#[tokio::test(flavor = "multi_thread")]
async fn a_helper_that_finished_leaves_its_place_and_one_at_work_keeps_its_own() {
    let mock = server(Revoked::default()).await;
    let dir = tempfile::tempdir().unwrap();
    let args = ["--helpers", "single", "--release", "seats.release"];
    let mut h = Harness::start(dir.path(), &mock.url, &args);
    let answer = h.reads("a1", "w-5").await;
    assert!(!is_refused(&answer), "{answer}");
    let of_a1 = calls(&mock, "lanes.get")[0].0.clone();
    // The end of another helper, or of one that never called, is not its end.
    for other in ["a2", "a3"] {
        assert_eq!(text(&h.finished(other).await), "{}");
    }
    let answer = h.reads("a2", "w-5").await;
    assert!(is_refused(&answer), "a1 is at work: {answer}");
    let answer = h.reads("a1", "w-5").await;
    assert!(!is_refused(&answer), "{answer}");
    assert_eq!(helpers_ended(&mock), Vec::<String>::new());

    assert_eq!(text(&h.finished("a1").await), "{}");
    until(|| !helpers_ended(&mock).is_empty()).await;
    let answer = h.reads("a2", "w-5").await;
    assert!(!is_refused(&answer), "{answer}");
    // Its own token ended it, once.
    assert_eq!(helpers_ended(&mock), [of_a1]);
}

/// Whoever goes on after its end gets a session again, under the same name and
/// on the same seat, and reads first what comes first.
#[tokio::test(flavor = "multi_thread")]
async fn a_helper_that_goes_on_after_its_end_reads_first_again() {
    let mock = server(Revoked::default()).await;
    let dir = tempfile::tempdir().unwrap();
    let args = [FIRST, ["--release", "seats.release"]].concat();
    let mut h = Harness::start(dir.path(), &mock.url, &args);
    let on = |seat: &str| json!({"workspace": "w-5", "seat": seat});
    let answer = h.call("a1", "cortex.ground", on("north")).await;
    assert!(!is_refused(&answer), "{answer}");
    let answer = h.reads("a1", "w-5").await;
    assert!(!is_refused(&answer), "{answer}");
    h.finished("a1").await;
    until(|| helpers_ended(&mock).len() == 1).await;

    let answer = h.reads("a1", "w-5").await;
    assert!(is_refused(&answer), "{answer}");
    assert!(text(&answer).contains("`cortex.ground`"), "{answer}");
    assert_eq!(calls(&mock, "lanes.get").len(), 1);
    let answer = h.call("a1", "cortex.ground", on("south")).await;
    assert!(text(&answer).contains("already"), "{answer}");
    let ground = json!({"workspace": "w-5"});
    let answer = h.call("a1", "cortex.ground", ground).await;
    assert!(!is_refused(&answer), "{answer}");
    let answer = h.reads("a1", "w-5").await;
    assert!(!is_refused(&answer), "{answer}");

    let exchanges = calls(&mock, "tokens.exchange");
    let of_the_seat: Vec<&Value> = exchanges
        .iter()
        .filter(|(_, sent)| sent["grant"] == SEATS[0].1)
        .map(|(_, sent)| &sent["session_label"])
        .collect();
    assert_eq!(of_the_seat.len(), 2, "{exchanges:?}");
    assert_eq!(of_the_seat[0], of_the_seat[1]);
    let used = calls(&mock, "lanes.get");
    assert_ne!(used[0].0, used[1].0);
    // It works on in the new one.
    assert_eq!(helpers_ended(&mock).len(), 1);
}

/// A call that is still under way when its helper finishes ends in the session
/// it began in. Without that it would open one that nobody ends.
#[tokio::test(flavor = "multi_thread")]
async fn a_session_is_ended_after_the_last_call_in_it() {
    let mock = server(Revoked::default()).await;
    let dir = tempfile::tempdir().unwrap();
    let args = [
        "--helpers",
        "single",
        "--release",
        "seats.release",
        "--runs",
        "pipelines.runs",
    ];
    let mut h = Harness::start(dir.path(), &mock.url, &args);
    let run = json!({"workspace": "w-5", "run": "run-1", "seconds": 30});
    let watch = h.begin("a1", "watch", run).await;
    until(|| calls(&mock, "pipelines.runs").len() == 1).await;
    assert_eq!(text(&h.finished("a1").await), "{}");
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(helpers_ended(&mock), Vec::<String>::new());

    let answer = h.answer(watch).await["result"].take();
    assert_eq!(told(&answer)["ended"], true, "{answer}");
    until(|| !helpers_ended(&mock).is_empty()).await;
    let looks = calls(&mock, "pipelines.runs");
    assert_eq!(looks.len(), 2);
    assert_eq!(looks[0].0, looks[1].0);
    assert_eq!(helpers_ended(&mock), [looks[0].0.clone()]);
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn a_program_told_to_stop_gives_its_seats_back() {
    for signal in [Some("-INT"), Some("-TERM"), None] {
        let mock = server(Revoked::default()).await;
        let dir = tempfile::tempdir().unwrap();
        let release = ["--release", "seats.release"];
        let mut h = Harness::start(dir.path(), &mock.url, &release);
        for agent in [MAIN, "a1"] {
            let answer = h.reads(agent, "w-5").await;
            assert!(!is_refused(&answer), "{answer}");
        }
        let Harness { mut child, to, .. } = h;
        match signal {
            Some(signal) => {
                let pid = child.id().unwrap().to_string();
                // The shell's own `kill`: a slim image has no program of that name.
                let mut kill = Command::new("sh");
                kill.args(["-c", "kill \"$1\" \"$2\"", "sh", signal, &pid]);
                assert!(kill.status().await.unwrap().success());
            }
            None => drop(to),
        }
        let ended = tokio::time::timeout(Duration::from_secs(5), child.wait());
        let ended = ended.await.expect("it ends in time").unwrap();
        assert!(ended.success(), "{signal:?}: {ended}");
        let mut released = calls(&mock, "seats.release");
        released.sort_by(|a, b| a.0.cmp(&b.0));
        let back = json!({"seat": "worker", "reason": "handoff", "workspace": "w-home"});
        let of = |token: &str| (token.to_string(), back.clone());
        assert_eq!(released, [of("exch_1"), of("exch_2")], "{signal:?}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_call_whose_agent_is_not_certain_reaches_no_server() {
    let mock = server(Revoked::default()).await;
    let dir = tempfile::tempdir().unwrap();
    let mut h = Harness::start(dir.path(), &mock.url, &[]);
    let call = json!({"name": "lanes.get", "arguments": {"workspace": "w-5"}});
    let mut unnamed = call.clone();
    unnamed["_meta"] = json!({"claudecode/toolUseId": "toolu_x"});
    let mut odd = call.clone();
    odd["_meta"] = json!({"claudecode/toolUseId": 7});
    for params in [call, unnamed, odd] {
        let answer = h.ask("tools/call", params).await["result"].take();
        assert!(is_refused(&answer), "{answer}");
        assert!(text(&answer).starts_with("Refused: "), "{answer}");
    }
    // An agent can't name an owner itself, nor learn that something can.
    let said = json!({"id": "toolu_y", "session": "s-1", "agent": "", "kind": "", "input": "{}"});
    let answer = h.call("a1", "name_caller", said).await;
    assert_eq!(
        text(&answer),
        "Refused: there is no tool `name_caller` here."
    );
    let mut forged = json!({"name": "lanes.get", "arguments": {}});
    forged["_meta"] = json!({"claudecode/toolUseId": "toolu_y"});
    let answer = h.ask("tools/call", forged).await["result"].take();
    assert!(is_refused(&answer), "{answer}");
    assert!(calls(&mock, "lanes.get").is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn no_agent_is_offered_a_tool_that_makes_tokens_or_moves_what_all_share() {
    let mock = server(Revoked::default()).await;
    let dir = tempfile::tempdir().unwrap();
    let first = ["--first", "cortex.ground"];
    let mut h = Harness::start(dir.path(), &mock.url, &first);
    let listed = h.ask("tools/list", json!({})).await;
    let tools = listed["result"]["tools"].as_array().unwrap().clone();
    let names: Vec<&str> = tools.iter().map(|t| t["name"].as_str().unwrap()).collect();
    let offered = [
        "cortex.ground",
        "notices.ack",
        "lanes.get",
        "stars.list_mine",
        "lanes.land",
        "trees.apply_patch",
        "trees.materialize",
        "pipelines.runs",
        "pipelines.run",
        "lanes.approve",
        "snapshots.approve",
        "archives.approve",
        "clearances.review",
        "pipelines.resume",
        "clearances.comment",
        "imports.start_git",
        "archives.set_remote",
        "sites.publish",
        "blobs.put",
        "snapshots.materialize",
        "trees.get",
        "archives.render",
        "archives.push",
        "archives.deploy_status",
        "seats.release",
        "materialize",
        "discard",
        "patch",
        "land",
        "publish",
    ];
    assert_eq!(names, offered);
    // The text that comes first is long, and must reach the agent whole.
    assert_eq!(
        tools[0]["_meta"]["anthropic/maxResultSizeChars"],
        json!(500_000)
    );

    let before = calls(&mock, "tokens.exchange").len();
    for tool in [
        "tokens.exchange",
        "tokens_exchange",
        "tokens.renew",
        "me.set_current_workspace",
        "grants.use",
    ] {
        let answer = h.call(MAIN, tool, json!({})).await;
        assert!(is_refused(&answer), "{answer}");
        assert!(text(&answer).contains("there is no tool"), "{answer}");
    }
    assert_eq!(calls(&mock, "tokens.exchange").len(), before);
    assert!(calls(&mock, "tokens.renew").is_empty());
}

/// Carbon Forge DIR-1: the program does nothing the server asks of an agent.
/// It holds the agent back until the agent has done it.
#[tokio::test(flavor = "multi_thread")]
async fn an_agent_grounds_itself_at_the_start_and_after_each_compaction() {
    let mock = server(Revoked::default()).await;
    let dir = tempfile::tempdir().unwrap();
    let args = ["--first", "cortex.ground", "--before", "notices.ack"];
    let mut h = Harness::start(dir.path(), &mock.url, &args);
    let ground = json!({"workspace": "w-5"});

    let answer = h.reads(MAIN, "w-5").await;
    assert!(is_refused(&answer), "{answer}");
    assert!(text(&answer).contains("`cortex.ground`"), "{answer}");
    // It was the agent's to call, and nobody has.
    assert!(calls(&mock, "cortex.ground").is_empty());
    assert!(calls(&mock, "notices.ack").is_empty());

    // An error is not the text.
    let broken = json!({"workspace": "w-broken"});
    let answer = h.call(MAIN, "cortex.ground", broken).await;
    assert!(is_refused(&answer), "{answer}");
    let answer = h.reads(MAIN, "w-broken").await;
    assert!(is_refused(&answer), "{answer}");

    // It answers in full, also to an agent that says it knows the text.
    let known = json!({"workspace": "w-5", "known_version": "v9"});
    let answer = h.call(MAIN, "cortex.ground", known).await;
    assert!(text(&answer).contains(GROUNDING), "{answer}");
    assert_eq!(calls(&mock, "cortex.ground")[1].1, ground);
    let answer = h.reads(MAIN, "w-5").await;
    assert!(!is_refused(&answer), "{answer}");
    // A helper has read nothing yet, and may answer notices before it does.
    let answer = h.reads("a1", "w-5").await;
    assert!(is_refused(&answer), "{answer}");
    let answer = h.call("a1", "notices.ack", ground.clone()).await;
    assert!(!is_refused(&answer), "{answer}");

    // One report is enough, and a second one does no harm.
    for reports in [1, 2] {
        for _ in 0..reports {
            h.compacted(MAIN).await;
        }
        let answer = h.reads(MAIN, "w-5").await;
        assert!(is_refused(&answer), "{answer}");
        assert!(text(&answer).contains("compacted"), "{answer}");
        h.call(MAIN, "cortex.ground", ground.clone()).await;
        let answer = h.reads(MAIN, "w-5").await;
        assert!(!is_refused(&answer), "{answer}");
    }
    // The agent did each of these, and it kept its session throughout.
    let grounded = calls(&mock, "cortex.ground");
    assert_eq!(grounded.len(), 4);
    assert!(grounded.iter().all(|(token, _)| token == "exch_1"));
    assert_eq!(calls(&mock, "notices.ack").len(), 1);
    assert_eq!(calls(&mock, "tokens.exchange").len(), 2);
}

/// Most of what comes first is the same in every workspace. An agent that goes
/// from one to the next is given each text once, and all of them when it comes
/// back to one, wants them, or its context was compacted. What it says it has
/// read counts for nothing.
#[tokio::test(flavor = "multi_thread")]
async fn an_agent_is_spared_only_what_another_workspace_just_gave_it() {
    let mock = server(Revoked::default()).await;
    let dir = tempfile::tempdir().unwrap();
    let first = ["--first", "cortex.ground"];
    let mut h = Harness::start(dir.path(), &mock.url, &first);
    let listed = h.ask("tools/list", json!({})).await;
    let takes = &listed["result"]["tools"][0]["inputSchema"]["properties"];
    assert_eq!(takes["whole"]["type"], "boolean", "{takes}");

    let ground = |workspace: &str| json!({"workspace": workspace});
    let claims = json!({"workspace": "w-5", "known_version": "2026-12-21"});
    let wants = json!({"workspace": "w-5", "whole": true});
    for (agent, arguments, rules) in [
        (MAIN, claims.clone(), Some("Rules")),
        (MAIN, ground("w-6"), None),
        (MAIN, ground("w-6"), Some("Rules")),
        (MAIN, ground("w-changed"), Some("New rules")),
        (MAIN, wants, Some("Rules")),
        ("a1", claims, Some("Rules")),
        ("a1", ground("w-5"), Some("Rules")),
    ] {
        let workspace = arguments["workspace"].as_str().unwrap().to_string();
        let answer = h.call(agent, "cortex.ground", arguments.clone()).await;
        let told = told(&answer);
        let of = format!("{agent} {arguments}: {told}");
        match rules {
            Some(rules) => assert_eq!(told["rules"]["body"], long(rules), "{of}"),
            None => {
                let instead = told["rules"]["body"].as_str().unwrap();
                assert!(instead.starts_with("Unchanged"), "{of}");
                assert!(instead.contains("`w-5`"), "{of}");
            }
        }
        // What is the workspace's own, or short, and every notice, is always there.
        assert_eq!(told["yours"]["body"], long(&workspace), "{of}");
        assert_eq!(told["rules"]["updated"], "2026-12-21");
        assert_eq!(told["_notices"][0], long("A notice"));
    }
    h.compacted(MAIN).await;
    let answer = h.call(MAIN, "cortex.ground", ground("w-6")).await;
    assert_eq!(told(&answer)["rules"]["body"], long("Rules"));
    assert_eq!(told(&answer)["yours"]["body"], long("w-6"));
    // The other agent still has its own.
    let answer = h.call("a1", "cortex.ground", ground("w-6")).await;
    assert_ne!(told(&answer)["rules"]["body"], long("Rules"));

    // The server is always asked for everything.
    for (_, arguments) in calls(&mock, "cortex.ground") {
        assert_eq!(arguments.as_object().unwrap().len(), 1, "{arguments}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_text_the_harness_gave_up_waiting_for_was_not_read() {
    let mock = server(Revoked::default()).await;
    let dir = tempfile::tempdir().unwrap();
    let first = ["--first", "cortex.ground"];
    let mut h = Harness::start(dir.path(), &mock.url, &first);
    h.ask("tools/list", json!({})).await;
    let ground = json!({"workspace": "w-5"});
    // The hook's own answer comes first, so the call and the word that it is
    // given up go out in one piece.
    let said = json!({"id": "toolu_g", "session": "s-1", "agent": "", "kind": "", "input": ground.to_string()});
    h.hook("name_caller", said).await;
    let call = json!({"jsonrpc": "2.0", "id": 900, "method": "tools/call", "params": {
        "name": "cortex.ground", "arguments": ground, "_meta": {"claudecode/toolUseId": "toolu_g"}}});
    let given_up = json!({"jsonrpc": "2.0", "method": "notifications/cancelled", "params": {"requestId": 900}});
    let both = format!("{call}\n{given_up}\n");
    h.to.write_all(both.as_bytes()).await.unwrap();
    while calls(&mock, "cortex.ground").is_empty() {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    tokio::time::sleep(Duration::from_millis(300)).await;
    let answer = h.reads(MAIN, "w-5").await;
    assert!(is_refused(&answer), "{answer}");
    assert!(!h.early.contains_key(&900));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_helper_works_on_the_seat_of_its_type_and_nobody_as_the_person() {
    let mock = server(Revoked::default()).await;
    let dir = tempfile::tempdir().unwrap();
    let args = ["--helpers", "person", "--helper-types", "Explore=hand"];
    let mut h = Harness::start(dir.path(), &mock.url, &args);
    let answer = h.reads("a1", "w-5").await;
    assert!(!is_refused(&answer), "{answer}");
    let exchanges = calls(&mock, "tokens.exchange");
    let of_hand = exchanges.last().unwrap();
    assert_eq!(of_hand.1["grant"], HAND);

    let lane = json!({"workspace": "w-5", "label": "x"});
    let said = json!({"id": "toolu_p", "session": "s-1", "agent": "a2", "kind": "Plan", "input": lane.to_string()});
    h.hook("name_caller", said).await;
    let params = json!({"name": "lanes.get", "arguments": lane, "_meta": {"claudecode/toolUseId": "toolu_p"}});
    let answer = h.ask("tools/call", params).await["result"].take();
    assert!(is_refused(&answer), "{answer}");
    assert!(text(&answer).contains("never acts as you"), "{answer}");
    assert_eq!(calls(&mock, "lanes.get").len(), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_token_the_server_no_longer_takes_is_exchanged_for_once() {
    let revoked = Revoked::default();
    let mock = server(revoked.clone()).await;
    let dir = tempfile::tempdir().unwrap();
    let mut h = Harness::start(dir.path(), &mock.url, &[]);
    let answer = h.reads(MAIN, "w-5").await;
    assert!(!is_refused(&answer), "{answer}");
    revoked.lock().unwrap().push("exch_1".into());
    let answer = h.reads(MAIN, "w-5").await;
    assert!(!is_refused(&answer), "{answer}");
    let exchanges = calls(&mock, "tokens.exchange");
    assert_eq!(exchanges.len(), 2);
    assert_eq!(
        exchanges[0].1["session_label"],
        exchanges[1].1["session_label"]
    );
    // The person's own sign-in is used for exchanges and for nothing else.
    let person = format!("Bearer {TOKEN}");
    for r in mock.requests() {
        if r.method == "tools/call" && r.headers["authorization"] == person {
            assert_eq!(r.body["params"]["name"], "tokens.exchange");
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_call_without_a_workspace_goes_to_the_profiles_own_or_nowhere() {
    let mock = server(Revoked::default()).await;
    let dir = tempfile::tempdir().unwrap();
    let mut h = Harness::start(dir.path(), &mock.url, &["--helpers", "hand"]);
    for empty in [json!({}), json!({"workspace": ""})] {
        let answer = h.call(MAIN, "lanes.get", empty).await;
        assert!(!is_refused(&answer), "{answer}");
    }
    let sent = calls(&mock, "lanes.get");
    assert!(sent.iter().all(|(_, args)| args["workspace"] == "w-home"));
    // `hand` has none, and a tool that takes none gets none.
    let answer = h.call("a1", "lanes.get", json!({})).await;
    assert!(is_refused(&answer), "{answer}");
    assert!(text(&answer).contains("names no workspace"), "{answer}");
    assert_eq!(calls(&mock, "lanes.get").len(), 2);
    let answer = h.call("a1", "stars.list_mine", json!({})).await;
    assert!(!is_refused(&answer), "{answer}");
    assert_eq!(calls(&mock, "stars.list_mine")[0].1, json!({}));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_refusal_of_the_servers_reaches_the_agent_with_all_it_says() {
    let mock = server(Revoked::default()).await;
    let dir = tempfile::tempdir().unwrap();
    let mut h = Harness::start(dir.path(), &mock.url, &[]);
    let none = json!({"workspace": "w-5", "label": "none"});
    let answer = h.call(MAIN, "lanes.get", none).await;
    assert!(is_refused(&answer), "{answer}");
    assert!(text(&answer).contains("No lane `none`."), "{answer}");
    let beside = answer["content"][1]["text"].as_str().unwrap();
    assert!(beside.contains("unknown"), "{answer}");
}

/// A harness ends the connection of all its agents over one message that is too
/// long. So such an answer is not passed on, and only its own call hears of it.
#[tokio::test(flavor = "multi_thread")]
async fn an_answer_too_long_for_the_harness_costs_no_other_call() {
    let mock = server(Revoked::default()).await;
    let dir = tempfile::tempdir().unwrap();
    let mut h = Harness::start(dir.path(), &mock.url, &[]);
    let huge = json!({"workspace": "w-5", "label": "huge"});
    let one = h.begin("a1", "lanes.get", huge.clone()).await;
    let other = h.begin("a2", "lanes.get", huge).await;
    let small = json!({"workspace": "w-5", "label": "x"});
    let small = h.begin(MAIN, "lanes.get", small).await;
    for n in [one, other] {
        let message = h.answer(n).await;
        let length = message.to_string().len();
        assert!(length < CUT_OFF, "{length} bytes on one line");
        let answer = &message["result"];
        assert!(is_refused(answer), "{answer}");
        assert!(text(answer).contains("too long"), "{answer}");
        // What the server put beside it still reaches the agent.
        let beside = answer["content"][1]["text"].as_str().unwrap();
        assert!(beside.contains("NOTE-1"), "{answer}");
    }
    let answer = h.answer(small).await["result"].take();
    assert!(!is_refused(&answer), "{answer}");
    // Each goes on in its own session.
    for agent in ["a1", "a2", MAIN] {
        let answer = h.reads(agent, "w-5").await;
        assert!(!is_refused(&answer), "{answer}");
    }
    assert_eq!(calls(&mock, "tokens.exchange").len(), 3);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_text_too_long_to_pass_on_was_not_read() {
    let mock = server(Revoked::default()).await;
    let dir = tempfile::tempdir().unwrap();
    let mut h = Harness::start(dir.path(), &mock.url, &FIRST);
    let ground = json!({"workspace": "w-huge"});
    let answer = h.call(MAIN, "cortex.ground", ground).await;
    assert!(is_refused(&answer), "the text was passed on");
    let answer = h.reads(MAIN, "w-huge").await;
    assert!(is_refused(&answer), "{answer}");
    assert!(calls(&mock, "lanes.get").is_empty());
}

/// One chat, two coordinators it started, and two workers of each. On one
/// thread the server's exchanges are in the order of its tokens.
#[tokio::test]
async fn seven_agents_at_once_each_work_on_the_seat_they_name() {
    let mock = server(Revoked::default()).await;
    let dir = tempfile::tempdir().unwrap();
    let mut h = Harness::start(dir.path(), &mock.url, &FIRST);
    let listed = h.ask("tools/list", json!({})).await;
    let takes = &listed["result"]["tools"][0]["inputSchema"]["properties"];
    assert_eq!(takes["seat"]["type"], "string", "{takes}");
    let agents = [
        (MAIN, "lead"),
        ("c1", "north"),
        ("c2", "south"),
        ("w1", "north-hand"),
        ("w2", "north-hand"),
        ("w3", "south-hand"),
        ("w4", "south-hand"),
    ];
    for tool in ["cortex.ground", "lanes.get"] {
        let mut under_way = Vec::new();
        for (agent, seat) in agents {
            let arguments = match tool {
                "lanes.get" => json!({"workspace": "w-5", "label": agent}),
                _ => json!({"workspace": "w-5", "seat": seat}),
            };
            under_way.push(h.begin(agent, tool, arguments).await);
        }
        for n in under_way {
            let answer = h.answer(n).await["result"].take();
            assert!(!is_refused(&answer), "{answer}");
        }
    }
    // The server hears nothing of the argument.
    for (_, sent) in calls(&mock, "cortex.ground") {
        assert_eq!(sent, json!({"workspace": "w-5"}));
    }

    let exchanges = calls(&mock, "tokens.exchange");
    let mut labels: Vec<&Value> = Vec::new();
    for (token, lane) in calls(&mock, "lanes.get") {
        let n: usize = token.replace("exch_", "").parse().unwrap();
        let opened = &exchanges[n - 1].1;
        let (_, seat) = agents.iter().find(|(a, _)| lane["label"] == *a).unwrap();
        let named = SEATS.iter().find(|(name, _)| name == seat);
        let grant = named.map_or(LEAD, |(_, grant)| *grant);
        assert_eq!(opened["grant"], grant, "{lane}: {opened}");
        assert!(!labels.contains(&&opened["session_label"]), "{opened}");
        labels.push(&opened["session_label"]);
    }
    assert_eq!((labels.len(), exchanges.len()), (7, 7));
}

#[tokio::test(flavor = "multi_thread")]
async fn an_agent_keeps_its_seat_and_gets_no_other_than_it_names() {
    let mock = server(Revoked::default()).await;
    let dir = tempfile::tempdir().unwrap();
    let mut h = Harness::start(dir.path(), &mock.url, &FIRST);
    let none = "no profile of that name";
    for (agent, seat, why) in [
        (MAIN, "north", "the main agent"),
        (MAIN, "lead", ""),
        ("a1", "nowhere", none),
        // This one is there and has no seat.
        ("a1", "person", none),
        ("a1", "north", ""),
        ("a1", "north", ""),
        ("a1", "south", "already"),
        ("a1", "nowhere", "already"),
    ] {
        let ground = json!({"workspace": "w-5", "seat": seat});
        let answer = h.call(agent, "cortex.ground", ground).await;
        assert_eq!(is_refused(&answer), !why.is_empty(), "{seat}: {answer}");
        assert!(text(&answer).contains(why), "{seat}: {answer}");
        let is_named = text(&answer).contains(&format!("`{seat}`"));
        assert_eq!(is_named, !why.is_empty(), "{seat}: {answer}");
    }
    h.compacted("a1").await;
    let again = json!({"workspace": "w-5", "seat": "north"});
    let answer = h.call("a1", "cortex.ground", again).await;
    assert!(!is_refused(&answer), "{answer}");
    let answer = h.reads("a1", "w-5").await;
    assert!(!is_refused(&answer), "{answer}");
    // One session for each of the two, and nothing sent for what was refused.
    let exchanges = calls(&mock, "tokens.exchange");
    let grants: Vec<&Value> = exchanges.iter().map(|(_, sent)| &sent["grant"]).collect();
    assert_eq!(grants, [LEAD, SEATS[0].1]);
    assert_eq!(calls(&mock, "cortex.ground").len(), 4);
}

/// A helper that names no seat works where it did before.
#[tokio::test(flavor = "multi_thread")]
async fn after_a_restart_a_helper_that_names_its_seat_gets_its_own_session_back() {
    let mock = server(Revoked::default()).await;
    let dir = tempfile::tempdir().unwrap();
    let args = [FIRST, ["--helper-types", "Explore=hand"]].concat();
    for _ in 0..2 {
        let mut h = Harness::start(dir.path(), &mock.url, &args);
        for seat in [json!("north"), Value::Null] {
            let agent = if seat.is_null() { "a2" } else { "a1" };
            let ground = json!({"workspace": "w-5", "seat": seat});
            let answer = h.call(agent, "cortex.ground", ground).await;
            assert!(!is_refused(&answer), "{answer}");
        }
        h.child.kill().await.unwrap();
    }
    let exchanges = calls(&mock, "tokens.exchange");
    let opened: Vec<(&Value, &Value)> = exchanges
        .iter()
        .map(|(_, sent)| (&sent["grant"], &sent["session_label"]))
        .collect();
    assert_eq!(opened.len(), 6, "{opened:?}");
    assert_eq!(opened[..3], opened[3..]);
    assert_eq!(opened[1].0, SEATS[0].1);
    assert_eq!(opened[2].0, HAND);
}

/// The folder for copies as the program is told of it.
fn copies(dir: &Path) -> String {
    dir.join("copies").display().to_string()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_copy_is_written_into_the_folder_and_only_a_copy_is_deleted() {
    let mock = server(Revoked::default()).await;
    let dir = tempfile::tempdir().unwrap();
    let folder = copies(dir.path());
    let mut h = Harness::start(dir.path(), &mock.url, &["--folder", &folder]);
    let tree = json!({"tree": "repos/x", "name": "x", "workspace": "w-5"});
    let answer = h.call("a1", "materialize", tree.clone()).await;
    assert!(!is_refused(&answer), "{answer}");
    let told: Value = serde_json::from_str(text(&answer)).unwrap();
    let copy = Path::new(&folder).join("x");
    assert_eq!(told["copy"], copy.display().to_string());
    // What the server sends beside its answer reaches the agent here too.
    let beside = answer["content"][1]["text"].as_str().unwrap();
    assert!(beside.contains("NOTE-2"), "{answer}");
    // It ran in the agent's own session.
    let asked = calls(&mock, "trees.materialize");
    assert_eq!(asked[0].1["workspace"], "w-5");
    assert!(asked[0].0.starts_with("exch_"), "{asked:?}");

    let code = std::fs::read_to_string(copy.join("a/b/code.txt")).unwrap();
    assert_eq!(code, "the code\n");
    let is_there = |name: &str| copy.join(name).symlink_metadata().is_ok();
    assert!(is_there("near") && is_there("a/b/up"));
    let of_the_tree = "\".carbon/materialized.json: ";
    assert!(told["skipped"].to_string().contains(of_the_tree), "{told}");
    for out in ["a/far", "out", "root", "through"] {
        assert!(!is_there(out), "{out}");
        let named = format!("\"{out}: ");
        assert!(told["skipped"].to_string().contains(&named), "{told}");
    }

    let again = h.call(MAIN, "materialize", tree).await;
    assert!(is_refused(&again), "{again}");

    // What the program did not write stays, whatever name is given for it:
    // also a copy the person made, whose marker does not say it is an agent's.
    let own = Path::new(&folder).join("mine");
    std::fs::create_dir_all(own.join(".carbon")).unwrap();
    let marker = std::fs::read_to_string(copy.join(".carbon/materialized.json")).unwrap();
    let mut marker: Value = serde_json::from_str(&marker).unwrap();
    marker.as_object_mut().unwrap().remove("for_agents");
    let theirs = own.join(".carbon/materialized.json");
    std::fs::write(theirs, marker.to_string()).unwrap();
    std::fs::write(dir.path().join("kept.txt"), "kept").unwrap();
    for name in ["mine", "..", "../copies/x", "x/a", "", ".", folder.as_str()] {
        let answer = h.call(MAIN, "discard", json!({"name": name})).await;
        assert!(is_refused(&answer), "{name}: {answer}");
    }
    assert!(own.is_dir() && is_there("near"));

    let answer = h.call(MAIN, "discard", json!({"name": "x"})).await;
    assert!(!is_refused(&answer), "{answer}");
    assert!(!copy.exists() && own.is_dir());
    assert!(dir.path().join("kept.txt").exists());
}

/// What no program deletes by itself, beside `copy`: a folder without a marker,
/// and a copy that does not say whose it is, as those of an older program.
fn of_nobody(copy: &Path) -> [PathBuf; 2] {
    let [plain, old] = ["plain", "old"].map(|name| copy.with_file_name(name));
    std::fs::create_dir_all(&plain).unwrap();
    std::fs::create_dir_all(old.join(".carbon")).unwrap();
    let marker = std::fs::read_to_string(copy.join(".carbon/materialized.json")).unwrap();
    let mut marker: Value = serde_json::from_str(&marker).unwrap();
    marker.as_object_mut().unwrap().remove("owner");
    assert_eq!(marker["for_agents"], true);
    std::fs::write(old.join(".carbon/materialized.json"), marker.to_string()).unwrap();
    [plain, old]
}

/// Waits until nothing is at `place` any more.
async fn gone(place: &Path) {
    let all = async {
        while place.exists() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    };
    let in_time = tokio::time::timeout(Duration::from_secs(20), all).await;
    assert!(in_time.is_ok(), "{} is still there", place.display());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_helpers_copies_go_when_it_ends_and_it_is_told_once_if_it_goes_on() {
    let mock = server(Revoked::default()).await;
    let dir = tempfile::tempdir().unwrap();
    let folder = copies(dir.path());
    let mut h = Harness::start(dir.path(), &mock.url, &["--folder", &folder]);
    let one = h.copies("a1", &folder, "one").await;
    let two = h.copies("a1", &folder, "two").await;
    let of_another = h.copies("a2", &folder, "of-another").await;
    let of_main = h.copies(MAIN, &folder, "of-main").await;
    let nobodys = of_nobody(&one);

    // A message that names no helper is not the main agent's end.
    let answer = h.finished(MAIN).await;
    assert!(is_refused(&answer), "{answer}");
    assert!(one.exists() && of_main.exists());

    let answer = h.finished("a1").await;
    assert_eq!(text(&answer), "{}", "{answer}");
    assert!(!one.exists() && !two.exists());
    assert!(of_another.join("a/b/code.txt").exists());
    assert!(of_main.join("a/b/code.txt").exists());
    assert!(nobodys.iter().all(|place| place.exists()));

    // Whoever goes on after its end learns it with the next answer, once.
    for (agent, times) in [("a2", 0), ("a1", 1), ("a1", 0), (MAIN, 0)] {
        let answer = h.reads(agent, "w-5").await;
        assert!(!is_refused(&answer), "{answer}");
        let said = answer.to_string().matches("copies of code").count();
        assert_eq!(said, times, "{agent}: {answer}");
    }
    let again = h.copies("a1", &folder, "one").await;
    assert!(again.join("a/b/code.txt").exists());

    // One that had no copy has lost none.
    h.finished("a3").await;
    let answer = h.reads("a3", "w-5").await;
    assert!(!answer.to_string().contains("copies of code"), "{answer}");
}

/// The program that the copy at `place` says it was made through.
fn made_through(place: &Path) -> String {
    let marker = std::fs::read_to_string(place.join(".carbon/materialized.json")).unwrap();
    let marker: Value = serde_json::from_str(&marker).unwrap();
    marker["owner"]["program"].as_str().unwrap().to_string()
}

/// Has the program of the copy at `place`, which has ended, say that it did so
/// long ago. It says when by itself, or another program does.
async fn ended_long_ago(place: &Path) {
    let program = made_through(place);
    let file = place.with_file_name(".carbon-programs").join(program);
    until(|| std::fs::read_to_string(&file).is_ok_and(|at| !at.is_empty())).await;
    std::fs::write(file, "1").unwrap();
}

/// A harness may cut its connection to the program and start another one, while
/// its agents go on reading the copies they made.
#[tokio::test(flavor = "multi_thread")]
async fn after_a_restart_an_agent_has_its_copies_and_those_of_nobody_go_in_time() {
    for is_killed in [false, true] {
        let mock = server(Revoked::default()).await;
        let dir = tempfile::tempdir().unwrap();
        let folder = copies(dir.path());
        let args = ["--folder", &folder];
        let mut h = Harness::start(dir.path(), &mock.url, &args);
        let of_main = h.copies(MAIN, &folder, "of-main").await;
        let of_helper = h.copies("a1", &folder, "of-helper").await;
        let of_idle = h.copies("a2", &folder, "of-idle").await;
        let nobodys = of_nobody(&of_main);
        if is_killed {
            h.child.kill().await.unwrap();
        } else {
            h.end().await;
        }
        for place in [&of_main, &of_helper, &of_idle] {
            assert!(place.join("a/b/code.txt").exists(), "{}", place.display());
        }

        let mut next = Harness::start(dir.path(), &mock.url, &args);
        for agent in [MAIN, "a1"] {
            next.reads(agent, "w-5").await;
        }
        assert_eq!(made_through(&of_main), made_through(&of_helper));
        assert_ne!(made_through(&of_main), made_through(&of_idle));
        ended_long_ago(&of_idle).await;
        gone(&of_idle).await;
        assert!(of_main.join("a/b/code.txt").exists());
        assert!(of_helper.join("a/b/code.txt").exists());
        assert!(nobodys.iter().all(|place| place.exists()));

        // All rules hold for them as if they were made through this program.
        let patch = json!({"workspace": "w-5", "tree": "repos/x", "lane": "fix/x",
            "intent": "remove", "copy": "of-main",
            "operations": [{"op": "remove", "entry_path": "a/b/code.txt"}]});
        told(&next.call(MAIN, "patch", patch).await);
        told(&next.call(MAIN, "discard", json!({"name": "of-main"})).await);
        assert!(!of_main.exists());
        next.finished("a1").await;
        assert!(!of_helper.exists());
    }
}

/// A helper may finish before it has called through the new program.
#[tokio::test(flavor = "multi_thread")]
async fn a_helper_that_ends_after_a_restart_leaves_no_copy() {
    let mock = server(Revoked::default()).await;
    let dir = tempfile::tempdir().unwrap();
    let folder = copies(dir.path());
    let args = ["--folder", &folder];
    let mut h = Harness::start(dir.path(), &mock.url, &args);
    let one = h.copies("a1", &folder, "one").await;
    let other = h.copies("a2", &folder, "other").await;
    h.end().await;

    let mut next = Harness::start(dir.path(), &mock.url, &args);
    let answer = next.finished("a1").await;
    assert!(!is_refused(&answer), "{answer}");
    assert!(!one.exists() && other.exists());
}

#[tokio::test(flavor = "multi_thread")]
async fn no_other_agent_and_no_other_run_gets_a_copy() {
    let mock = server(Revoked::default()).await;
    let dir = tempfile::tempdir().unwrap();
    let folder = copies(dir.path());
    let args = ["--folder", &folder];
    let mut h = Harness::start(dir.path(), &mock.url, &args);
    let of_main = h.copies(MAIN, &folder, "of-main").await;
    let of_helper = h.copies("a1", &folder, "of-helper").await;
    let before = made_through(&of_main);
    h.end().await;

    let mut other_run = Harness::start(dir.path(), &mock.url, &args);
    other_run.session = "s-9";
    for agent in [MAIN, "a1"] {
        other_run.reads(agent, "w-5").await;
    }
    let mut next = Harness::start(dir.path(), &mock.url, &args);
    next.reads("a2", "w-5").await;
    for place in [&of_main, &of_helper] {
        assert_eq!(made_through(place), before, "{}", place.display());
    }

    // One that comes too late gets none either.
    ended_long_ago(&of_main).await;
    next.reads(MAIN, "w-5").await;
    gone(&of_main).await;
    gone(&of_helper).await;
}

/// When a person clears the chat the harness names another session. The run is
/// the same, and so are its agents.
#[tokio::test(flavor = "multi_thread")]
async fn a_cleared_chat_keeps_its_copies_over_a_restart() {
    let mock = server(Revoked::default()).await;
    let dir = tempfile::tempdir().unwrap();
    let folder = copies(dir.path());
    let args = ["--folder", &folder];
    let mut h = Harness::start(dir.path(), &mock.url, &args);
    let of_main = h.copies(MAIN, &folder, "of-main").await;
    let of_helper = h.copies("a1", &folder, "of-helper").await;
    let before = made_through(&of_main);
    h.session = "s-2";
    for agent in [MAIN, "a1"] {
        h.reads(agent, "w-5").await;
    }
    h.end().await;

    let mut next = Harness::start(dir.path(), &mock.url, &args);
    next.session = "s-2";
    for agent in [MAIN, "a1"] {
        next.reads(agent, "w-5").await;
    }
    for place in [&of_main, &of_helper] {
        assert_ne!(made_through(place), before, "{}", place.display());
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn when_the_run_has_ended_the_copies_of_its_program_go_at_once_and_no_others() {
    let mock = server(Revoked::default()).await;
    let dir = tempfile::tempdir().unwrap();
    let folder = copies(dir.path());
    let args = ["--folder", &folder];
    let mut other = Harness::start(dir.path(), &mock.url, &args);
    let theirs = other.copies(MAIN, &folder, "theirs").await;
    let mut h = Harness::start(dir.path(), &mock.url, &args);
    let of_main = h.copies(MAIN, &folder, "of-main").await;
    let of_helper = h.copies("a1", &folder, "of-helper").await;
    let nobodys = of_nobody(&of_main);

    let said = json!({"session": "s-1", "agent": "", "kind": ""});
    let answer = h.hook("run_ended", said).await;
    assert_eq!(text(&answer), "{}", "{answer}");
    assert!(!of_main.exists() && !of_helper.exists());
    // One that was still being written then goes with the program.
    let late = h.copies(MAIN, &folder, "late").await;
    h.end().await;
    assert!(!late.exists());
    assert!(theirs.join("a/b/code.txt").exists());
    assert!(nobodys.iter().all(|place| place.exists()));
}

/// A program that is killed deletes nothing any more. What tells it from one
/// that runs is no name and no number of a process: both may be used again.
#[tokio::test(flavor = "multi_thread")]
async fn a_start_deletes_the_copies_of_a_program_long_dead_and_none_of_a_running_one() {
    let mock = server(Revoked::default()).await;
    let dir = tempfile::tempdir().unwrap();
    let folder = copies(dir.path());
    let args = ["--folder", &folder];
    let mut running = Harness::start(dir.path(), &mock.url, &args);
    let theirs = running.copies("a1", &folder, "theirs").await;
    let mut killed = Harness::start(dir.path(), &mock.url, &args);
    let left = killed.copies("a1", &folder, "left").await;
    let nobodys = of_nobody(&left);
    killed.child.kill().await.unwrap();
    ended_long_ago(&left).await;

    let mut next = Harness::start(dir.path(), &mock.url, &args);
    gone(&left).await;
    // The name is free again.
    let left = next.copies("a1", &folder, "left").await;
    assert!(left.join("a/b/code.txt").exists());
    assert!(theirs.join("a/b/code.txt").exists());
    assert!(nobodys.iter().all(|place| place.exists()));
}

/// `carbon mcp clear-copies` for `folder`, and what it answered.
async fn cleared(dir: &Path, folder: &str) -> Value {
    let said = Command::new(env!("CARGO_BIN_EXE_carbon"))
        .args(["--json", "mcp", "clear-copies", "--folder", folder])
        .env_remove("CARBON_TOKEN")
        .env_remove("CARBON_PROFILE")
        .env("CARBON_KEYRING", "off")
        .env("CARBON_CONFIG", dir.join("none.toml"))
        .env("CARBON_SERVER", "http://127.0.0.1:9/api/mcp")
        .stdin(Stdio::null())
        .output()
        .await
        .unwrap();
    assert!(said.status.success(), "{said:?}");
    serde_json::from_slice(&said.stdout).unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_person_clears_left_over_copies_by_the_same_rule() {
    let mock = server(Revoked::default()).await;
    let dir = tempfile::tempdir().unwrap();
    let folder = copies(dir.path());
    let nothing = json!({"folder": folder, "deleted": [], "failed": []});
    assert_eq!(cleared(dir.path(), &folder).await, nothing);
    assert!(!Path::new(&folder).exists());

    let args = ["--folder", &folder];
    let mut killed = Harness::start(dir.path(), &mock.url, &args);
    let left = killed.copies(MAIN, &folder, "left").await;
    let nobodys = of_nobody(&left);
    killed.child.kill().await.unwrap();

    // Its agent may still come for it.
    assert_eq!(cleared(dir.path(), &folder).await, nothing);
    assert!(left.exists());
    ended_long_ago(&left).await;
    let answer = cleared(dir.path(), &folder).await;
    assert_eq!(answer["deleted"], json!(["left"]), "{answer}");
    assert!(!left.exists());
    assert!(nobodys.iter().all(|place| place.exists()));

    let mut running = Harness::start(dir.path(), &mock.url, &args);
    let theirs = running.copies(MAIN, &folder, "theirs").await;
    assert_eq!(cleared(dir.path(), &folder).await, nothing);
    assert!(theirs.join("a/b/code.txt").exists());
}

/// A test that fails first is stored before its mend, on the same lane. To see
/// it fail, the lane is read up to the test's checkpoint.
#[tokio::test(flavor = "multi_thread")]
async fn a_copy_can_be_of_a_lane_up_to_a_checkpoint_or_of_a_revision() {
    let mock = server(Revoked::default()).await;
    let dir = tempfile::tempdir().unwrap();
    let folder = copies(dir.path());
    let mut h = Harness::start(dir.path(), &mock.url, &["--folder", &folder]);
    let of = |name: &str, more: Value| {
        let mut arguments = json!({"workspace": "w-5", "tree": "repos/x", "name": name});
        let more = more.as_object().unwrap().clone();
        arguments.as_object_mut().unwrap().extend(more);
        arguments
    };
    let red = of("red", json!({"lane": "fix/x", "through": "red"}));
    let answer = h.call(MAIN, "materialize", red).await;
    assert_eq!(told(&answer)["through"]["name"], "red", "{answer}");
    let answer = h
        .call(MAIN, "materialize", of("old", json!({"revision": 7})))
        .await;
    assert_eq!(told(&answer)["revision_id"], 7, "{answer}");

    let asked = calls(&mock, "trees.materialize");
    assert_eq!(asked[0].1["lane"], "fix/x");
    assert_eq!(asked[0].1["through"], "red");
    assert_eq!(asked[1].1["revision_id"], 7);
    for wrong in [
        json!({"through": "red"}),
        json!({"revision": 7, "lane": "fix/x"}),
        json!({"revision": "7"}),
    ] {
        let answer = h.call(MAIN, "materialize", of("no", wrong)).await;
        assert!(is_refused(&answer), "{answer}");
    }
    assert_eq!(calls(&mock, "trees.materialize").len(), asked.len());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_patch_takes_files_from_the_folder_but_none_of_a_copy() {
    let mock = server(Revoked::default()).await;
    let dir = tempfile::tempdir().unwrap();
    let folder = copies(dir.path());
    let mut h = Harness::start(dir.path(), &mock.url, &["--folder", &folder]);
    let tree = json!({"tree": "repos/x", "name": "x", "workspace": "w-5", "lane": "fix/x"});
    told(&h.call(MAIN, "materialize", tree).await);
    let inside = |name: &str| Path::new(&folder).join(name);
    let bytes = [0xff_u8, 0, 1];
    std::fs::write(inside("new.txt"), "new\n").unwrap();
    std::fs::write(inside("new.bin"), bytes).unwrap();
    let secret = dir.path().join("secret.txt");
    std::fs::write(&secret, "secret").unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(&secret, inside("leak")).unwrap();

    let patch = |operations: Value| {
        let mut arguments = json!({"workspace": "w-5", "tree": "repos/x", "lane": "fix/x",
            "intent": "add", "copy": "x"});
        arguments["operations"] = operations;
        arguments
    };
    let good = patch(json!([
        {"op": "upsert", "entry_path": "new.txt", "from_file": "new.txt"},
        {"op": "upsert", "entry_path": "new.bin", "from_file": "new.bin"},
        {"op": "remove", "entry_path": "a/b/code.txt"},
    ]));
    told(&h.call(MAIN, "patch", good.clone()).await);
    // The base of each whole entry is what the copy held.
    let sent = json!({"workspace": "w-5", "path": "repos/x", "lane": "fix/x", "intent": "add",
    "operations": [
        {"op": "upsert", "entry_path": "new.txt", "content_text": "new\n"},
        {"op": "upsert", "entry_path": "new.bin", "sha256": blob_hash(&bytes)},
        {"op": "remove", "entry_path": "a/b/code.txt"},
    ],
    "expected_entries": {
        "new.txt": null, "new.bin": null, "a/b/code.txt": blob_hash(b"the code\n"),
    }});
    assert_eq!(calls(&mock, "trees.apply_patch")[0].1, sent);

    let outside = secret.display().to_string();
    let mut wrong = Vec::new();
    for file in [
        "../secret.txt",
        "leak",
        outside.as_str(),
        "x/a/b/code.txt",
        "x/near",
        "none.txt",
        "",
    ] {
        // One good file before it, which is not sent either.
        wrong.push(patch(json!([
            {"op": "upsert", "entry_path": "new.bin", "from_file": "new.bin"},
            {"op": "upsert", "entry_path": "y", "from_file": file},
        ])));
    }
    for operation in [
        json!({"op": "patch", "entry_path": "y", "from_file": "new.txt"}),
        json!({"op": "upsert", "entry_path": "y", "from_file": "new.txt", "content_text": "y"}),
        json!({"op": "upsert", "entry_path": ".carbon/materialized.json", "content_text": "{}"}),
    ] {
        wrong.push(patch(json!([operation])));
    }
    for (key, value) in [("lane", " "), ("tree", "repos/y"), ("copy", "none")] {
        let mut other = good.clone();
        other[key] = json!(value);
        wrong.push(other);
    }
    for arguments in wrong {
        let answer = h.call(MAIN, "patch", arguments.clone()).await;
        assert!(is_refused(&answer), "{arguments}: {answer}");
        assert!(!answer.to_string().contains("secret\""), "{answer}");
    }
    assert_eq!(calls(&mock, "trees.apply_patch").len(), 1);
    assert_eq!(calls(&mock, "blobs.put").len(), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn what_lands_is_what_was_tested() {
    let mock = server(Revoked::default()).await;
    let dir = tempfile::tempdir().unwrap();
    let folder = copies(dir.path());
    let mut h = Harness::start(dir.path(), &mock.url, &["--folder", &folder]);
    let tree = json!({"tree": "repos/x", "name": "x", "workspace": "w-5", "lane": "fix/x"});
    told(&h.call(MAIN, "materialize", tree).await);
    let (of_the_copy, named) = ("c".repeat(64), "d".repeat(64));
    let land = |lane: &str| json!({"workspace": "w-5", "lane": lane, "intent": "it works"});
    let with = |lane: &str, key: &str, value: &str| {
        let mut arguments = land(lane);
        arguments[key] = json!(value);
        arguments
    };
    let mut both = with("fix/x", "copy", "x");
    both["composition_hash"] = json!(named);
    for arguments in [
        land("fix/x"),
        both,
        with("fix/y", "copy", "x"),
        with("fix/x", "copy", "y"),
    ] {
        let answer = h.call(MAIN, "land", arguments).await;
        assert!(is_refused(&answer), "{answer}");
    }
    assert!(calls(&mock, "lanes.land").is_empty());

    told(&h.call(MAIN, "land", with("fix/x", "copy", "x")).await);
    let by_hash = with("fix/x", "composition_hash", &named);
    told(&h.call(MAIN, "land", by_hash).await);
    let sent = calls(&mock, "lanes.land");
    for ((_, sent), hash) in sent.iter().zip([of_the_copy, named]) {
        let wanted = json!({"workspace": "w-5", "label": "fix/x", "intent": "it works",
            "expected_composition_hash": hash});
        assert_eq!(*sent, wanted);
    }
    assert_eq!(sent.len(), 2);
}

#[tokio::test(flavor = "multi_thread")]
async fn publish_pushes_what_was_named_with_its_remote_and_nothing_else() {
    let mock = server(Revoked::default()).await;
    let dir = tempfile::tempdir().unwrap();
    let mut h = Harness::start(dir.path(), &mock.url, &[]);
    let named = |tree: &str| json!({"tree": format!("repos/{tree}"), "remote": format!("https://github.com/o/{tree}.git")});
    let publish = |trees: Value| json!({"workspace": "w-5", "cut": "v1", "trees": trees});
    // `repos/x` pins `repos/y`, which is pushed before it.
    let other = json!({"tree": "repos/y", "remote": "https://github.com/o/other.git"});
    let bare = json!({"tree": "repos/y"});
    for (trees, all) in [
        (Value::Null, true),
        (json!([]), true),
        (json!([named("x")]), false),
        (json!([named("x"), other]), false),
        (json!([named("x"), bare]), false),
    ] {
        let answer = h.call(MAIN, "publish", publish(trees)).await;
        assert!(is_refused(&answer), "{answer}");
        for tree in ["x", "y", "z"] {
            let remote = format!("https://github.com/o/{tree}.git");
            let is_told = text(&answer).contains(&remote);
            assert_eq!(is_told, all || tree != "z", "{tree}: {answer}");
        }
    }
    let wrong = h.call(MAIN, "publish", publish(json!(["repos/x"]))).await;
    assert!(is_refused(&wrong), "{wrong}");
    assert!(calls(&mock, "archives.render").is_empty());

    let two = publish(json!([named("x"), named("y")]));
    let answer = told(&h.call(MAIN, "publish", two).await);
    assert_eq!(answer["published"][0]["tree"], "repos/y");
    assert_eq!(answer["published"][1]["tree"], "repos/x");
    // Where one fails, the agent learns which were pushed before it.
    let three = publish(json!([named("x"), named("y"), named("z")]));
    let answer = h.call(MAIN, "publish", three).await;
    assert!(is_refused(&answer), "{answer}");
    let said = text(&answer);
    assert!(said.contains("the remote took none"), "{answer}");
    let before = "Pushed before that: repos/y, repos/x";
    assert!(said.contains(before), "{answer}");
    let pushed = calls(&mock, "archives.push");
    let trees: Vec<&str> = pushed
        .iter()
        .map(|(_, args)| args["tree"].as_str().unwrap())
        .collect();
    let wanted = ["repos/y", "repos/x", "repos/y", "repos/x", "repos/z"];
    assert_eq!(trees, wanted);
}

/// A harness asks this before it starts the program, with the options it will
/// start it with. An answer that is no is about the profile that is meant.
#[tokio::test]
async fn whether_it_serves_agents_is_answered_without_a_sign_in() {
    let dir = tempfile::tempdir().unwrap();
    let config = dir.path().join("config.toml");
    let profiles = format!("[profiles.lead]\ngrant = \"{LEAD}\"\n[profiles.person]\n");
    std::fs::write(&config, profiles).unwrap();
    let cases: [(&[&str], &str); 7] = [
        (&["--main", "lead"], ""),
        (
            &["--main", "lead", "--helpers", "", "--helper-types", ""],
            "",
        ),
        (&[], "The profile `default` has no seat"),
        (&["--main", ""], "The profile `default` has no seat"),
        (&["--main", "nobody"], "There is no profile `nobody`"),
        (
            &["--main", "lead", "--helpers", "person"],
            "The profile `person` has no seat",
        ),
        (
            &["--main", "lead", "--helper-types", "Explore=nobody"],
            "There is no profile `nobody`",
        ),
    ];
    for (args, missing) in cases {
        let said = Command::new(env!("CARGO_BIN_EXE_carbon"))
            .args(["mcp", "proxy", "--agents", "--check"])
            .args(args)
            .env_remove("CARBON_TOKEN")
            .env_remove("CARBON_PROFILE")
            .env("CARBON_KEYRING", "file")
            .env("CARBON_TOKEN_DIR", dir.path().join("tokens"))
            .env("CARBON_CONFIG", &config)
            .env("CARBON_SERVER", "http://127.0.0.1:9/api/mcp")
            .stdin(Stdio::null())
            .output()
            .await
            .unwrap();
        // 1, and not the 2 of a carbon that does not know these options.
        let code = i32::from(!missing.is_empty());
        assert_eq!(said.status.code(), Some(code), "{args:?}: {said:?}");
        assert!(said.stdout.is_empty(), "{args:?}: {said:?}");
        let errors = String::from_utf8_lossy(&said.stderr);
        assert!(errors.contains(missing), "{args:?}: {errors}");
        assert_eq!(errors.contains("--grant"), code == 1, "{args:?}: {errors}");
    }
}

/// A harness that gets an error for the list of tools shows neither the person
/// nor the agent why.
#[tokio::test(flavor = "multi_thread")]
async fn without_a_seat_the_first_tool_is_there_and_says_what_is_missing() {
    let mock = server(Revoked::default()).await;
    let dir = tempfile::tempdir().unwrap();
    let args = ["--main", "person", "--first", "cortex.ground"];
    let mut h = Harness::start(dir.path(), &mock.url, &args);
    let listed = h.ask("tools/list", json!({})).await;
    let tools = listed["result"]["tools"].as_array().expect("a list");
    assert_eq!(tools.len(), 1, "{listed}");
    assert_eq!(tools[0]["name"], "cortex.ground");
    let about = tools[0]["description"].as_str().unwrap();
    assert!(about.contains("`person` has no seat"), "{about}");
    for tool in ["cortex.ground", "lanes.get"] {
        let answer = h.call(MAIN, tool, json!({"workspace": "w-5"})).await;
        assert!(is_refused(&answer), "{answer}");
        assert!(text(&answer).contains("`person` has no seat"), "{answer}");
    }
    assert!(calls(&mock, "tokens.exchange").is_empty());
    assert!(calls(&mock, "cortex.ground").is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn the_harness_is_told_once_the_servers_tools_can_be_had_again() {
    let revoked = Revoked::default();
    let mock = server(revoked.clone()).await;
    let dir = tempfile::tempdir().unwrap();
    let first = ["--first", "cortex.ground"];
    let mut h = Harness::start(dir.path(), &mock.url, &first);
    revoked.lock().unwrap().push(TOKEN.into());
    let hello = h.ask("initialize", json!({})).await;
    let tools = &hello["result"]["capabilities"]["tools"];
    assert_eq!(tools["listChanged"], true);
    let listed = h.ask("tools/list", json!({})).await;
    let tools = listed["result"]["tools"].as_array().expect("a list");
    assert_eq!(tools.len(), 1, "{listed}");

    revoked.lock().unwrap().clear();
    let workspace = json!({"workspace": "w-5"});
    let answer = h.call(MAIN, "cortex.ground", workspace).await;
    assert!(text(&answer).contains(GROUNDING), "{answer}");
    let listed = h.ask("tools/list", json!({})).await;
    let tools = listed["result"]["tools"].as_array().unwrap();
    assert!(tools.iter().any(|t| t["name"] == "lanes.get"), "{listed}");
    let answer = h.reads(MAIN, "w-5").await;
    assert!(!is_refused(&answer), "{answer}");
    let news = h.wrote.matches("notifications/tools/list_changed").count();
    assert_eq!(news, 1, "{}", h.wrote);
}

/// How often the server was asked for its tools. It gives them in two pages.
fn lists(mock: &Mock) -> usize {
    let seen = mock.requests();
    seen.iter().filter(|r| r.method == "tools/list").count() / 2
}

/// A release of the server: `lanes.get` takes `fields`, and there is a new tool.
fn has_a_release(mock: &Mock) {
    let takes = json!({"type": "object", "properties": {
        "workspace": {"type": "string"}, "label": {"type": "string"},
        "fields": {"type": "array", "items": {"type": "string"}}}});
    mock.changes.set_schema("lanes.get", takes);
    mock.changes.add_tool("lanes.newest");
}

/// Waits until `is_so`.
async fn until(is_so: impl Fn() -> bool) {
    let all = async {
        while !is_so() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    };
    let in_time = tokio::time::timeout(Duration::from_secs(20), all).await;
    assert!(in_time.is_ok(), "not in time");
}

/// A harness keeps the list of tools it was given. After a release of the
/// server it would send what that list knows, for as long as the chat goes on.
#[tokio::test(flavor = "multi_thread")]
async fn the_harness_is_told_when_the_servers_tools_changed() {
    let ground = json!({"workspace": "w-5"});
    let refused = json!({"workspace": "w-5", "label": "x", "fields": "[\"status\"]"});
    let marked = json!({"workspace": "w-5", "label": "marked"});
    for (agent, lane, refuses) in [
        (MAIN, &refused, true),
        ("a1", &refused, true),
        (MAIN, &marked, false),
    ] {
        let mock = server(Revoked::default()).await;
        let dir = tempfile::tempdir().unwrap();
        let mut h = Harness::start(dir.path(), &mock.url, &FIRST);
        let listed = h.ask("tools/list", json!({})).await;
        assert!(!names(&listed).contains(&"lanes.newest"), "{listed}");
        h.call(agent, "cortex.ground", ground.clone()).await;
        let sessions = calls(&mock, "tokens.exchange").len();

        has_a_release(&mock);
        let answer = h.call(agent, "lanes.get", lane.clone()).await;
        assert_eq!(is_refused(&answer), refuses, "{answer}");
        h.is_told_of_tools().await;
        let listed = h.ask("tools/list", json!({})).await;
        assert!(names(&listed).contains(&"lanes.newest"), "{listed}");
        let tools = listed["result"]["tools"].as_array().unwrap();
        let tool = tools.iter().find(|t| t["name"] == "lanes.get").unwrap();
        let takes = &tool["inputSchema"]["properties"];
        assert_eq!(takes["fields"]["type"], "array", "{tool}");

        // The agent works on in its session, and what it has read still counts.
        for tool in ["lanes.get", "lanes.newest"] {
            let answer = h.call(agent, tool, ground.clone()).await;
            assert!(!is_refused(&answer), "{answer}");
        }
        assert_eq!(calls(&mock, "tokens.exchange").len(), sessions);
        let news = h.wrote.matches("notifications/tools/list_changed").count();
        assert_eq!(news, 1, "{}", h.wrote);
    }
}

/// Most refused arguments are an agent's mistake and no release.
#[tokio::test(flavor = "multi_thread")]
async fn a_list_that_did_not_change_is_not_announced() {
    let mock = server(Revoked::default()).await;
    let dir = tempfile::tempdir().unwrap();
    let mut h = Harness::start(dir.path(), &mock.url, &[]);
    h.ask("tools/list", json!({})).await;
    assert_eq!(lists(&mock), 1);
    let wrong = json!({"workspace": "w-5", "label": "x", "fields": "status"});
    let answer = h.call(MAIN, "lanes.get", wrong.clone()).await;
    assert!(is_refused(&answer), "{answer}");
    until(|| lists(&mock) == 2).await;
    // It looked in vain, so the next mistakes do not make it look at once.
    for _ in 0..3 {
        tokio::time::sleep(Duration::from_millis(100)).await;
        let answer = h.call(MAIN, "lanes.get", wrong.clone()).await;
        assert!(is_refused(&answer), "{answer}");
    }
    h.reads(MAIN, "w-5").await;
    assert_eq!(lists(&mock), 2);
    assert!(!h.wrote.contains("list_changed"), "{}", h.wrote);
}

/// A harness shows all its agents one list, that of the main agent's seat. A
/// helper on a seat with fewer tools was told that a tool it sees is unknown.
#[tokio::test(flavor = "multi_thread")]
async fn an_agent_is_told_when_its_own_seat_lacks_a_tool_of_the_list() {
    let mock = server(Revoked::default()).await;
    let dir = tempfile::tempdir().unwrap();
    let folder = copies(dir.path());
    let args = ["--helpers", "hand", "--folder", &folder];
    let mut h = Harness::start(dir.path(), &mock.url, &args);
    let listed = h.ask("tools/list", json!({})).await;
    // The main agent has the first token, the helper the second.
    let withheld = ["pipelines.runs", "trees.materialize"];
    mock.changes.withhold("exch_2", &withheld);

    let runs = |_: &str| json!({"workspace": "w-5"});
    let copy = |name: &str| json!({"workspace": "w-5", "tree": "repos/x", "name": name});
    type Arguments<'a> = &'a dyn Fn(&str) -> Value;
    let cases: [(&str, Arguments<'_>, &str); 2] = [
        ("pipelines.runs", &runs, "pipelines.runs"),
        // One of the program's own, which calls the server's.
        ("materialize", &copy, "trees.materialize"),
    ];
    for (tool, arguments, lacks) in cases {
        assert!(names(&listed).contains(&tool), "{listed}");
        let answer = h.call("a1", tool, arguments("of-a1")).await;
        assert!(is_refused(&answer), "{answer}");
        let said = text(&answer);
        // The tool, both profiles, and the grant a person would change.
        for part in ["`lead`", "`hand`", HAND, &format!("`{lacks}`")] {
            assert!(said.contains(part), "{part}: {answer}");
        }
        for wrong in ["Unknown tool", "the server does not offer"] {
            assert!(!said.contains(wrong), "{answer}");
        }
        let answer = h.call(MAIN, tool, arguments("of-main")).await;
        assert!(!is_refused(&answer), "{answer}");
    }
    // What the server sent beside its refusal still reaches the agent.
    let answer = h.call("a1", "pipelines.runs", runs("")).await;
    let beside = answer["content"][1]["text"].as_str().unwrap_or_default();
    assert!(beside.contains("r-404"), "{answer}");
    // The helper works on with the tools it has.
    let answer = h.reads("a1", "w-5").await;
    assert!(!is_refused(&answer), "{answer}");
    let exchanges = calls(&mock, "tokens.exchange");
    let grants: Vec<&Value> = exchanges.iter().map(|(_, sent)| &sent["grant"]).collect();
    assert_eq!(grants, [LEAD, HAND]);
}

/// No harness says for which agent it asks for the tools. So a helper whose seat
/// has fewer of them learns it with the first answer it is given.
#[tokio::test(flavor = "multi_thread")]
async fn a_helper_is_told_first_which_tools_of_the_list_its_seat_leaves_out() {
    let mock = server(Revoked::default()).await;
    let dir = tempfile::tempdir().unwrap();
    let args = [&FIRST[..], &["--helpers", "hand"]].concat();
    let mut h = Harness::start(dir.path(), &mock.url, &args);
    let listed = h.ask("tools/list", json!({})).await;
    // The main agent has the first token, the helper the second.
    let withheld = ["pipelines.runs", "sites.publish", "tokens.renew"];
    mock.changes.withhold("exch_2", &withheld);

    let in_5 = json!({"workspace": "w-5"});
    let answer = h.call("a1", "cortex.ground", in_5.clone()).await;
    assert!(!is_refused(&answer), "{answer}");
    assert!(text(&answer).contains(GROUNDING), "{answer}");
    let content = answer["content"].as_array().unwrap();
    let said = content.last().unwrap()["text"].as_str().unwrap();
    for part in ["`pipelines.runs`", "`sites.publish`", "`hand`", HAND] {
        assert!(said.contains(part), "{part}: {said}");
    }
    // One it has, one of the program's own, and one no agent is offered.
    for other in ["`lanes.get`", "`materialize`", "`tokens.renew`"] {
        assert!(!said.contains(other), "{other}: {said}");
    }

    // Said once, and again when it is gone from the agent's context or wanted.
    let is_told = |answer: &Value| answer.to_string().contains("pipelines.runs");
    let in_6 = json!({"workspace": "w-6"});
    let answer = h.call("a1", "cortex.ground", in_6).await;
    assert!(!is_refused(&answer) && !is_told(&answer), "{answer}");
    let whole = json!({"workspace": "w-5", "whole": true});
    let answer = h.call("a1", "cortex.ground", whole).await;
    assert!(is_told(&answer), "{answer}");
    h.compacted("a1").await;
    let answer = h.call("a1", "cortex.ground", in_5.clone()).await;
    assert!(is_told(&answer), "{answer}");

    // The main agent's seat has every tool of the list, which stays as it was.
    let answer = h.call(MAIN, "cortex.ground", in_5).await;
    assert!(!is_refused(&answer) && !is_told(&answer), "{answer}");
    let again = h.ask("tools/list", json!({})).await;
    assert_eq!(names(&again), names(&listed));
    assert!(names(&again).contains(&"pipelines.runs"), "{again}");
}

/// Where the main agent's own seat has lost a tool, the list is what is wrong.
#[tokio::test(flavor = "multi_thread")]
async fn a_tool_the_main_agents_seat_lost_goes_from_the_list() {
    let mock = server(Revoked::default()).await;
    let dir = tempfile::tempdir().unwrap();
    let mut h = Harness::start(dir.path(), &mock.url, &[]);
    let listed = h.ask("tools/list", json!({})).await;
    assert!(names(&listed).contains(&"pipelines.runs"), "{listed}");

    mock.changes.withhold("exch_1", &["pipelines.runs"]);
    let runs = json!({"workspace": "w-5"});
    let answer = h.call(MAIN, "pipelines.runs", runs).await;
    assert!(is_refused(&answer), "{answer}");
    h.is_told_of_tools().await;
    let listed = h.ask("tools/list", json!({})).await;
    assert!(!names(&listed).contains(&"pipelines.runs"), "{listed}");
    assert!(names(&listed).contains(&"lanes.get"), "{listed}");
}

/// The tools are those of the main agent's seat. Where only a helper works, that
/// seat is held no longer than it takes to ask for them.
#[tokio::test(flavor = "multi_thread")]
async fn a_look_for_new_tools_keeps_no_seat_and_tells_who_subscribed() {
    let mock = server(Revoked::default()).await;
    let dir = tempfile::tempdir().unwrap();
    let args = [&ON_SINGLE[..], &["--helpers", "hand"]].concat();
    let mut h = Harness::start(dir.path(), &mock.url, &args);
    let newest = json!({"io.modelcontextprotocol/protocolVersion": "2026-07-28"});
    h.ask("tools/list", json!({"_meta": newest})).await;
    until(|| calls(&mock, "seats.release").len() == 1).await;
    let wants = json!({"_meta": newest, "notifications": {"toolsListChanged": true}});
    let stream = h.send("subscriptions/listen", wants).await;
    let ground = json!({"workspace": "w-5"});
    h.call("a1", "cortex.ground", ground).await;

    has_a_release(&mock);
    let lane = json!({"workspace": "w-5", "label": "x", "fields": "status"});
    let answer = h.call("a1", "lanes.get", lane).await;
    assert!(is_refused(&answer), "{answer}");
    h.is_told_of_tools().await;
    let method = "notifications/tools/list_changed";
    let news = json!({"jsonrpc": "2.0", "method": method, "params": {
        "_meta": {"io.modelcontextprotocol/subscriptionId": stream}}});
    let said: Vec<&Value> = h.said.iter().filter(|s| s["method"] == method).collect();
    assert_eq!(said, [&news]);
    until(|| calls(&mock, "seats.release").len() == 2).await;
    let answer = h.reads("a1", "w-5").await;
    assert!(!is_refused(&answer), "{answer}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_folder_that_is_no_full_path_takes_no_copy() {
    let mock = server(Revoked::default()).await;
    let dir = tempfile::tempdir().unwrap();
    let mut h = Harness::start(dir.path(), &mock.url, &["--folder", "copies"]);
    let tree = json!({"tree": "repos/x", "name": "x", "workspace": "w-5"});
    let answer = h.call(MAIN, "materialize", tree).await;
    assert!(is_refused(&answer), "{answer}");
    assert!(text(&answer).contains("not a full path"), "{answer}");
}

/// A server may answer a code with its grounding and ask for it on each later
/// call. The program carries it, and the agent sees nothing of it.
#[tokio::test(flavor = "multi_thread")]
async fn a_code_that_comes_with_the_grounding_goes_with_that_agents_calls_there() {
    let mock = server(Revoked::default()).await;
    let dir = tempfile::tempdir().unwrap();
    let folder = copies(dir.path());
    let args = [
        "--folder",
        &folder,
        "--first",
        "cortex.ground",
        "--before",
        "notices.ack",
    ];
    let mut h = Harness::start(dir.path(), &mock.url, &args);
    let of = |workspace: &str| json!({"workspace": workspace});
    let places = [("a1", "w-code"), ("a1", "w-code-2"), ("a2", "w-code")];
    for (agent, workspace) in places {
        let answer = h.call(agent, "cortex.ground", of(workspace)).await;
        assert!(!is_refused(&answer), "{answer}");
        assert!(answer.get("_meta").is_none(), "{answer}");
    }
    for sent in beside(&mock, "cortex.ground") {
        assert_eq!(sent["carries_grounding_code"], true, "{sent}");
    }
    for (agent, workspace) in places {
        let answer = h.reads(agent, workspace).await;
        assert!(!is_refused(&answer), "{answer}");
    }
    let code = |code: &str| json!({"grounding_code": code, "carbon-scm.com/answers": "short"});
    let no_code = json!({"carbon-scm.com/answers": "short"});
    assert_eq!(
        beside(&mock, "lanes.get"),
        [code("CODE-1"), code("CODE-2"), code("CODE-3")]
    );
    // The calls that a tool of the program's own makes carry it too.
    let tree = json!({"tree": "repos/x", "name": "x", "workspace": "w-code-2"});
    told(&h.call("a1", "materialize", tree).await);
    assert_eq!(
        beside(&mock, "trees.materialize"),
        [json!({"grounding_code": "CODE-2"})]
    );

    h.compacted("a1").await;
    assert!(is_refused(&h.reads("a1", "w-code").await));
    h.call("a1", "notices.ack", of("w-code")).await;
    let acked = beside(&mock, "notices.ack");
    assert_eq!(acked, std::slice::from_ref(&no_code));
    h.reads("a2", "w-code").await;
    assert_eq!(beside(&mock, "lanes.get")[3], code("CODE-3"));
    h.call("a1", "cortex.ground", of("w-code")).await;
    let last = beside(&mock, "cortex.ground").pop().unwrap();
    assert_eq!(
        last,
        json!({"carries_grounding_code": true, "carbon-scm.com/answers": "short"})
    );
    h.reads("a1", "w-code").await;
    assert_eq!(beside(&mock, "lanes.get")[4], code("CODE-4"));

    // A workspace whose grounding came without one.
    h.call("a1", "cortex.ground", of("w-5")).await;
    h.reads("a1", "w-5").await;
    assert_eq!(beside(&mock, "lanes.get")[5], no_code);
    let wrote = h.end().await;
    assert!(!wrote.contains("CODE-"), "{wrote}");
}

#[tokio::test(flavor = "multi_thread")]
async fn the_programs_own_tools_wait_for_the_grounding_too() {
    let mock = server(Revoked::default()).await;
    let dir = tempfile::tempdir().unwrap();
    let folder = copies(dir.path());
    let args = ["--folder", &folder, "--first", "cortex.ground"];
    let mut h = Harness::start(dir.path(), &mock.url, &args);
    let tree = json!({"tree": "repos/x", "name": "x", "workspace": "w-5"});
    let answer = h.call(MAIN, "materialize", tree.clone()).await;
    assert!(is_refused(&answer), "{answer}");
    assert!(text(&answer).contains("`cortex.ground`"), "{answer}");
    assert!(!Path::new(&folder).exists());
    h.call(MAIN, "cortex.ground", json!({"workspace": "w-5"}))
        .await;
    let answer = h.call(MAIN, "materialize", tree).await;
    assert!(!is_refused(&answer), "{answer}");
}

#[tokio::test(flavor = "multi_thread")]
async fn watch_answers_once_the_run_has_ended() {
    let mock = server(Revoked::default()).await;
    let dir = tempfile::tempdir().unwrap();
    let args = ["--runs", "pipelines.runs"];
    let mut h = Harness::start(dir.path(), &mock.url, &args);
    let run = |id: &str, seconds: u32| json!({"workspace": "w-5", "run": id, "seconds": seconds});
    let answer = h.call(MAIN, "watch", run("run-1", 0)).await;
    let told: Value = serde_json::from_str(text(&answer)).unwrap();
    assert_eq!(told["ended"], false);
    let answer = h.call(MAIN, "watch", run("run-1", 30)).await;
    let told: Value = serde_json::from_str(text(&answer)).unwrap();
    assert_eq!(told["ended"], true);
    assert_eq!(told["run"]["conclusion"], "success");
    let answer = h.call(MAIN, "watch", run("run-7", 0)).await;
    assert!(is_refused(&answer), "{answer}");
}

/// A server that lists a short answer for the first tool and for one more.
async fn server_with_short_answers() -> Mock {
    let mock = server(Revoked::default()).await;
    let answer =
        json!({"type": "string", "enum": ["short", "whole"], "description": "Default: whole."});
    let takes = json!({"type": "object", "properties": {
        "workspace": {"type": "string"}, "item": {"type": "string"}, "answer": answer}});
    mock.changes.add_tool("items.claim");
    for tool in ["cortex.ground", "items.claim"] {
        mock.changes.set_schema(tool, takes.clone());
    }
    mock
}

/// zaru ITEM-2454: an agent does not have to ask for the short answer, and can
/// still have the whole one.
#[tokio::test(flavor = "multi_thread")]
async fn an_agent_gets_the_short_answer_unless_it_asks_for_the_whole() {
    let mock = server_with_short_answers().await;
    let dir = tempfile::tempdir().unwrap();
    let mut h = Harness::start(dir.path(), &mock.url, &FIRST);
    let listed = h.ask("tools/list", json!({})).await;
    let tools = listed["result"]["tools"].as_array().unwrap();
    for name in ["cortex.ground", "items.claim"] {
        let tool = tools.iter().find(|t| t["name"] == name).unwrap();
        let answer = &tool["inputSchema"]["properties"]["answer"];
        assert_eq!(answer["enum"], json!(["short", "whole"]), "{name}");
        // Here the short one is what an agent gets without asking.
        let about = answer["description"].as_str().unwrap();
        assert!(!about.contains("Default: whole"), "{about}");
    }

    for (arguments, answer) in [
        (json!({"workspace": "w-5"}), "short"),
        (json!({"workspace": "w-5", "whole": true}), "whole"),
        (json!({"workspace": "w-5", "answer": "whole"}), "whole"),
    ] {
        let given = h.call(MAIN, "cortex.ground", arguments.clone()).await;
        assert!(text(&given).contains(GROUNDING), "{given}");
        let sent = calls(&mock, "cortex.ground").pop().unwrap().1;
        assert_eq!(
            sent,
            json!({"workspace": "w-5", "answer": answer}),
            "{arguments}"
        );
    }
    for (arguments, answer) in [
        (json!({"workspace": "w-5", "item": "1"}), "short"),
        (
            json!({"workspace": "w-5", "item": "1", "answer": "whole"}),
            "whole",
        ),
    ] {
        let given = h.call(MAIN, "items.claim", arguments).await;
        assert!(!is_refused(&given), "{given}");
        let sent = calls(&mock, "items.claim").pop().unwrap().1;
        assert_eq!(sent["answer"], answer);
    }
    // A tool that lists no short answer is called as the agent called it.
    h.reads(MAIN, "w-5").await;
    let sent = calls(&mock, "lanes.get").pop().unwrap().1;
    assert_eq!(sent, json!({"workspace": "w-5", "label": "x"}));
}

/// The server may be older than the list this program has, after a step back to
/// an earlier release. It refused the argument and did nothing, so the call goes
/// out once more as the agent made it.
#[tokio::test(flavor = "multi_thread")]
async fn a_server_that_knows_no_short_answer_refuses_no_call_for_it() {
    let mock = server_with_short_answers().await;
    let dir = tempfile::tempdir().unwrap();
    let mut h = Harness::start(dir.path(), &mock.url, &FIRST);
    h.call(MAIN, "cortex.ground", json!({"workspace": "w-5"}))
        .await;
    let own = json!({"workspace": "w-5", "item": "older"});
    let given = h.call(MAIN, "items.claim", own.clone()).await;
    assert!(!is_refused(&given), "{given}");
    let sent: Vec<Value> = calls(&mock, "items.claim")
        .into_iter()
        .map(|c| c.1)
        .collect();
    assert_eq!(sent.len(), 2);
    assert_eq!(sent[0]["answer"], "short");
    assert_eq!(sent[1], own);
    // What the agent itself asked for is not taken back.
    let asks = json!({"workspace": "w-5", "item": "older", "answer": "short"});
    let given = h.call(MAIN, "items.claim", asks).await;
    assert!(is_refused(&given), "{given}");
    assert_eq!(calls(&mock, "items.claim").len(), 3);
}

const UNACKNOWLEDGED: &str = "This session has made 10 tool calls since a notice reached it without notices.ack: NOTE-5; clear it with notices.ack";

/// What a server puts into each answer while a notice waits.
fn waiting() -> Value {
    json!({"pending": 1, "notices": [{"key": "NOTE-5", "text": "Look at this"}],
        "clear_with": {"tool": "notices.ack",
            "arguments": {"workspace": "w-5", "notices": ["NOTE-5"], "answer": "ack"}}})
}

/// A server where a notice waits from the look at the runs with the number
/// `at` on, or from the start for 0, until it is acknowledged. While it waits,
/// `most` calls are answered and every further one is refused, as Carbon Forge
/// does it. The run `run-1` ends once the notice is acknowledged.
async fn server_with_a_notice(at: usize, most: usize) -> Mock {
    #[derive(Default)]
    struct Seen {
        looks: usize,
        counted: usize,
        is_acknowledged: bool,
    }
    Mock::builder()
        .tools(TOOLS)
        .accept(&["exch_1"])
        .start(move |base, blobs| {
            let seen = Mutex::new(Seen::default());
            let (hash, size) = (blob_hash(b"code\n"), 5);
            let url = serve_blob_into(&blobs, &base, &hash, b"code\n");
            let entries = [ManifestEntry::file("code.txt", "100644", &hash, size)];
            let manifest = manifest_hash(&entries).unwrap();
            let mut wire = serde_json::to_value(&entries).unwrap();
            wire[0]["url"] = json!(url);
            handler(move |name, args| {
                let mut seen = seen.lock().unwrap();
                if name == "tokens.exchange" {
                    return Reply::Json(json!({
                        "access_token": "exch_1",
                        "token_type": "Bearer",
                        "expires_in": 3600,
                        "grant": {"id": args["grant"], "seat": "worker"},
                        "session": {"id": "s-1", "label": args["session_label"]}
                    }));
                }
                if name == "notices.ack" {
                    seen.is_acknowledged = true;
                    return Reply::Json(json!({"acknowledged": 1}));
                }
                if name == "pipelines.runs" {
                    seen.looks += 1;
                }
                let waits = !seen.is_acknowledged && seen.looks >= at;
                if waits {
                    if seen.counted == most {
                        let fields = json!({"notices": "unacknowledged"});
                        return Reply::Rpc(
                            -32000,
                            UNACKNOWLEDGED.into(),
                            json!({ "fields": fields }),
                        );
                    }
                    seen.counted += 1;
                }
                let finished_at = seen.is_acknowledged.then_some("2026-12-30T10:00:00Z");
                let mut answer = match name {
                    "pipelines.runs" => json!({"runs": [
                        {"id": "run-1", "finished_at": finished_at, "conclusion": "success"}
                    ]}),
                    "trees.materialize" => json!({
                        "tree_id": "t-1", "path": "repos/x", "manifest_sha256": manifest,
                        "revision_id": 7, "entries": wire, "next_offset": null,
                        "through": null, "composition_hash": null
                    }),
                    "snapshots.materialize" => json!({
                        "snapshot_id": "snap-1", "next_offset": null,
                        "entries": [{"kind": "tree", "entity_id": "t-1", "path": "repos/x"}]
                    }),
                    "trees.get" => json!({
                        "archive_remote": {"host": "github", "remote": "https://github.com/o/x.git"},
                        "entries": [], "next_offset": null
                    }),
                    _ => json!({"tool": name}),
                };
                if waits {
                    answer["_notices_actionable"] = waiting();
                }
                Reply::Json(answer)
            })
        })
        .await
}

fn watch_of_run_1(seconds: u32) -> Value {
    json!({"workspace": "w-5", "run": "run-1", "seconds": seconds})
}

/// Each look counts as a call of the agent's session. A watch that went on
/// past a notice used up the calls the agent has left to answer it, and then
/// failed although the run went on.
#[tokio::test(flavor = "multi_thread")]
async fn a_watch_ends_with_the_notice_that_arrives_and_a_new_one_goes_on() {
    let mock = server_with_a_notice(2, 10).await;
    let dir = tempfile::tempdir().unwrap();
    let mut h = Harness::start(dir.path(), &mock.url, &["--runs", "pipelines.runs"]);
    let answer = told(&h.call(MAIN, "watch", watch_of_run_1(60)).await);
    assert_eq!(answer["ended"], false);
    assert_eq!(answer["run"]["id"], "run-1");
    assert_eq!(answer["_notices_actionable"], waiting());
    // The program lends a notice no weight of its own.
    let next = answer["next"].as_str().unwrap();
    assert!(next.contains("no approval"), "{next}");
    assert!(!next.contains("act on it"), "{next}");
    // One look before the notice, and one that brought it.
    assert_eq!(calls(&mock, "pipelines.runs").len(), 2);
    // The program answers no notice in the agent's place.
    assert!(calls(&mock, "notices.ack").is_empty());

    let clear = waiting()["clear_with"]["arguments"].take();
    let answer = h.call(MAIN, "notices.ack", clear).await;
    assert!(!is_refused(&answer), "{answer}");
    let answer = told(&h.call(MAIN, "watch", watch_of_run_1(60)).await);
    assert_eq!(answer["ended"], true);
    assert_eq!(answer["run"]["conclusion"], "success");
    for key in ["_notices_actionable", "next"] {
        assert!(answer.get(key).is_none(), "{answer}");
    }
}

/// Other calls of the session may use up what is left between two looks.
#[tokio::test(flavor = "multi_thread")]
async fn a_watch_refused_for_a_notice_answers_the_run_as_it_last_saw_it() {
    let mock = server_with_a_notice(2, 0).await;
    let dir = tempfile::tempdir().unwrap();
    let mut h = Harness::start(dir.path(), &mock.url, &["--runs", "pipelines.runs"]);
    let answer = told(&h.call(MAIN, "watch", watch_of_run_1(60)).await);
    assert_eq!(answer["ended"], false);
    assert_eq!(answer["run"]["id"], "run-1");
    // The server's words stand apart from the program's.
    assert_eq!(answer["refused"], UNACKNOWLEDGED);
    let next = answer["next"].as_str().unwrap();
    assert!(next.contains("no approval"), "{next}");
    assert!(!next.contains(UNACKNOWLEDGED), "{next}");
    // One that saw nothing yet has nothing to answer: it is refused.
    let answer = h.call(MAIN, "watch", watch_of_run_1(60)).await;
    assert!(is_refused(&answer), "{answer}");
    assert!(text(&answer).contains(UNACKNOWLEDGED), "{answer}");
    assert_eq!(calls(&mock, "pipelines.runs").len(), 3);
}

/// The rule stays whole for an agent's own calls, and a look is one of them.
#[tokio::test(flavor = "multi_thread")]
async fn the_eleventh_call_past_a_notice_is_refused_as_before() {
    let mock = server_with_a_notice(1, 10).await;
    let dir = tempfile::tempdir().unwrap();
    let mut h = Harness::start(dir.path(), &mock.url, &["--runs", "pipelines.runs"]);
    told(&h.call(MAIN, "watch", watch_of_run_1(60)).await);
    for _ in 0..9 {
        let answer = h.reads(MAIN, "w-5").await;
        assert!(!is_refused(&answer), "{answer}");
    }
    let answer = h.reads(MAIN, "w-5").await;
    assert!(is_refused(&answer), "{answer}");
    assert!(text(&answer).contains(UNACKNOWLEDGED), "{answer}");
}

/// A server puts the notices that wait into its answer itself. A tool that
/// builds an answer of its own from it must not lose them.
#[tokio::test(flavor = "multi_thread")]
async fn the_programs_own_tools_hand_on_the_notices_that_wait() {
    let mock = server_with_a_notice(0, 100).await;
    let dir = tempfile::tempdir().unwrap();
    let folder = copies(dir.path());
    let mut h = Harness::start(dir.path(), &mock.url, &["--folder", &folder]);
    let tree = json!({"tree": "repos/x", "name": "x", "workspace": "w-5"});
    let patch = json!({"workspace": "w-5", "tree": "repos/x", "lane": "fix/x", "intent": "add",
        "operations": [{"op": "remove", "entry_path": "y"}]});
    let hash = "d".repeat(64);
    let land = json!({"workspace": "w-5", "lane": "fix/x", "intent": "it works",
        "composition_hash": hash});
    for (tool, arguments) in [("materialize", tree), ("patch", patch), ("land", land)] {
        let answer = h.call(MAIN, tool, arguments).await;
        assert_eq!(told(&answer)["_notices_actionable"], waiting(), "{tool}");
        let times = answer.to_string().matches("_notices_actionable").count();
        assert_eq!(times, 1, "{tool}: {answer}");
    }
    // A refusal of the program's own, after the server has answered.
    let publish = json!({"workspace": "w-5", "cut": "v1", "trees": []});
    let answer = h.call(MAIN, "publish", publish).await;
    assert!(is_refused(&answer), "{answer}");
    let beside = answer["content"][1]["text"].as_str().expect("the notices");
    let beside: Value = serde_json::from_str(beside).unwrap();
    assert_eq!(beside["_notices_actionable"], waiting());
    // `discard` asks the server nothing, so it has none to hand on.
    let answer = h.call(MAIN, "discard", json!({"name": "x"})).await;
    assert_eq!(told(&answer), json!({"discarded": "x"}));
}

/// Waits until the server has answered `n` looks at the runs.
async fn looked(mock: &Mock, n: usize) {
    while calls(mock, "pipelines.runs").len() < n {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    // The server notes a look before it answers it.
    tokio::time::sleep(Duration::from_millis(300)).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_watch_ends_with_the_session_it_began_in() {
    let revoked = Revoked::default();
    let mock = server(revoked.clone()).await;
    let dir = tempfile::tempdir().unwrap();
    let mut h = Harness::start(dir.path(), &mock.url, &["--runs", "pipelines.runs"]);
    let watch = h.begin(MAIN, "watch", watch_of_run_1(60)).await;
    looked(&mock, 1).await;
    revoked.lock().unwrap().push("exch_1".into());
    let answer = told(&h.answer(watch).await["result"]);
    assert_eq!(calls(&mock, "tokens.exchange").len(), 1);
    assert_eq!(answer["ended"], false);
    assert_eq!(answer["run"]["id"], "run-1");
    let next = answer["next"].as_str().unwrap();
    assert!(next.contains("session"), "{next}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_watch_the_harness_gave_up_looks_no_more() {
    let mock = server(Revoked::default()).await;
    let dir = tempfile::tempdir().unwrap();
    let mut h = Harness::start(dir.path(), &mock.url, &["--runs", "pipelines.runs"]);
    let watch = h.begin(MAIN, "watch", watch_of_run_1(60)).await;
    looked(&mock, 1).await;
    let given_up = json!({"jsonrpc": "2.0", "method": "notifications/cancelled",
        "params": {"requestId": watch}});
    h.write(given_up).await;
    // The next look would come after five seconds.
    tokio::time::sleep(Duration::from_secs(7)).await;
    assert_eq!(calls(&mock, "pipelines.runs").len(), 1);
    let answer = h.reads(MAIN, "w-5").await;
    assert!(!is_refused(&answer), "{answer}");
    assert!(!h.early.contains_key(&watch));
}

#[tokio::test(flavor = "multi_thread")]
async fn an_agent_has_three_watches_at_once_at_most() {
    let mock = server(Revoked::default()).await;
    let dir = tempfile::tempdir().unwrap();
    let args = ["--runs", "pipelines.runs", "--helpers", "hand"];
    let mut h = Harness::start(dir.path(), &mock.url, &args);
    // This run does not end.
    let run = |seconds: u32| json!({"workspace": "w-5", "run": "run-9", "seconds": seconds});
    let mut watches = Vec::new();
    for _ in 0..3 {
        watches.push(h.begin(MAIN, "watch", run(8)).await);
    }
    looked(&mock, 3).await;
    let answer = h.call(MAIN, "watch", run(0)).await;
    assert!(is_refused(&answer), "{answer}");
    assert!(text(&answer).contains("3 watches"), "{answer}");
    // Another agent has its own.
    told(&h.call("a1", "watch", run(0)).await);
    for watch in watches {
        told(&h.answer(watch).await["result"]);
    }
    told(&h.call(MAIN, "watch", run(0)).await);
}

/// What a server answers in place of every result until the agent closes it.
fn broadcast() -> Value {
    json!({"message": "NOT CARRIED OUT: \"The server restarts at noon.\"",
        "notice_instead_of_result": true,
        "close_with": {"tool": "broadcasts.ack", "arguments": {"broadcasts": ["b-1"]}}})
}

/// A server that gives [`broadcast`] in place of every result once it has
/// answered `n` calls of `tool`, until the agent closes it. The run `run-1`
/// ends once that is done.
async fn server_with_a_broadcast(tool: &'static str, n: usize) -> Mock {
    let tools = [TOOLS, &["broadcasts.ack"]].concat();
    Mock::builder()
        .tools(&tools)
        .accept(&["exch_1"])
        .start(move |_, _| {
            let answered = AtomicUsize::new(0);
            let is_closed = AtomicBool::new(false);
            handler(move |name, args| {
                if name == "tokens.exchange" {
                    return Reply::Json(json!({
                        "access_token": "exch_1",
                        "token_type": "Bearer",
                        "expires_in": 3600,
                        "grant": {"id": args["grant"], "seat": "worker"},
                        "session": {"id": "s-1", "label": args["session_label"]}
                    }));
                }
                if name == "broadcasts.ack" {
                    is_closed.store(true, Ordering::SeqCst);
                    return Reply::Json(json!({"closed": 1}));
                }
                let is_closed = is_closed.load(Ordering::SeqCst);
                if !is_closed && answered.load(Ordering::SeqCst) >= n {
                    return Reply::Json(broadcast());
                }
                if name == tool {
                    answered.fetch_add(1, Ordering::SeqCst);
                }
                let finished_at = is_closed.then_some("2026-12-30T10:00:00Z");
                Reply::Json(match name {
                    "pipelines.runs" => json!({"runs": [
                        {"id": "run-1", "finished_at": finished_at, "conclusion": "success"}
                    ]}),
                    "snapshots.materialize" => json!({
                        "snapshot_id": "snap-1", "next_offset": null,
                        "entries": [
                            {"kind": "tree", "entity_id": "t-1", "path": "repos/x"},
                            {"kind": "tree", "entity_id": "t-2", "path": "repos/y"}
                        ]
                    }),
                    "trees.get" => {
                        let tree = args["path_or_id"].as_str().unwrap();
                        json!({"archive_remote": {"host": "github", "remote": remote_of(tree)},
                            "entries": [], "next_offset": null})
                    }
                    _ => json!({"tool": name}),
                })
            })
        })
        .await
}

fn remote_of(tree: &str) -> String {
    format!("https://github.com/o/{}.git", tree.replace("repos/", ""))
}

/// The agent has to read the notice, and how to close it, whichever tool it
/// called. The program does neither in its place, and sends nothing again.
#[tokio::test(flavor = "multi_thread")]
async fn the_programs_own_tools_answer_a_notice_in_place_of_a_result_whole() {
    let mock = server_with_a_broadcast("", 0).await;
    let dir = tempfile::tempdir().unwrap();
    let folder = copies(dir.path());
    let args = ["--folder", &folder, "--runs", "pipelines.runs"];
    let mut h = Harness::start(dir.path(), &mock.url, &args);
    let hash = "d".repeat(64);
    let patch = json!({"workspace": "w-5", "tree": "repos/x", "lane": "fix/x", "intent": "add",
        "operations": [{"op": "remove", "entry_path": "y"}]});
    let cases = [
        (
            "materialize",
            "trees.materialize",
            json!({"workspace": "w-5", "tree": "repos/x", "name": "x"}),
        ),
        ("patch", "trees.apply_patch", patch.clone()),
        (
            "land",
            "lanes.land",
            json!({"workspace": "w-5", "lane": "fix/x", "intent": "it works",
                "composition_hash": hash}),
        ),
        (
            "publish",
            "snapshots.materialize",
            json!({"workspace": "w-5", "cut": "v1", "trees": []}),
        ),
        ("watch", "pipelines.runs", watch_of_run_1(60)),
    ];
    for (tool, asks, arguments) in cases {
        let answer = h.call(MAIN, tool, arguments).await;
        assert_eq!(told(&answer), broadcast(), "{tool}");
        // Which call it was, and which one the agent makes again.
        let after = answer["content"][1]["text"].as_str().expect("what it was");
        assert!(after.contains(asks), "{tool}: {after}");
        assert!(after.contains(&format!("`{tool}`")), "{tool}: {after}");
        assert!(after.contains("no approval"), "{tool}: {after}");
        assert_eq!(calls(&mock, asks).len(), 1, "{tool}");
    }
    assert!(!Path::new(&folder).join("x").exists());
    assert!(calls(&mock, "broadcasts.ack").is_empty());

    let close = broadcast()["close_with"]["arguments"].take();
    let answer = h.call(MAIN, "broadcasts.ack", close).await;
    assert!(!is_refused(&answer), "{answer}");
    let answer = told(&h.call(MAIN, "patch", patch).await);
    assert_eq!(answer["tool"], "trees.apply_patch");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_watch_ends_with_a_notice_in_place_of_a_look() {
    let mock = server_with_a_broadcast("pipelines.runs", 1).await;
    let dir = tempfile::tempdir().unwrap();
    let mut h = Harness::start(dir.path(), &mock.url, &["--runs", "pipelines.runs"]);
    let answer = told(&h.call(MAIN, "watch", watch_of_run_1(60)).await);
    assert_eq!(answer["ended"], false);
    assert_eq!(answer["run"]["id"], "run-1");
    assert_eq!(answer["notice"], broadcast());
    let next = answer["next"].as_str().unwrap();
    assert!(next.contains("no approval"), "{next}");
    assert_eq!(calls(&mock, "pipelines.runs").len(), 2);
    assert!(calls(&mock, "broadcasts.ack").is_empty());

    let close = broadcast()["close_with"]["arguments"].take();
    h.call(MAIN, "broadcasts.ack", close).await;
    let answer = told(&h.call(MAIN, "watch", watch_of_run_1(60)).await);
    assert_eq!(answer["ended"], true);
    assert!(answer.get("notice").is_none(), "{answer}");
}

/// The notice says that nothing was done, which is true of one call of the
/// server's only.
#[tokio::test(flavor = "multi_thread")]
async fn a_publish_that_meets_a_notice_midway_says_what_was_pushed() {
    let mock = server_with_a_broadcast("archives.push", 1).await;
    let dir = tempfile::tempdir().unwrap();
    let mut h = Harness::start(dir.path(), &mock.url, &[]);
    let trees = ["repos/x", "repos/y"].map(|t| json!({"tree": t, "remote": remote_of(t)}));
    let publish = json!({"workspace": "w-5", "cut": "v1", "trees": trees});
    let answer = h.call(MAIN, "publish", publish).await;
    assert_eq!(told(&answer), broadcast());
    let pushed = calls(&mock, "archives.push");
    assert_eq!(pushed.len(), 1);
    let before = format!(
        "Pushed before that: {}",
        pushed[0].1["tree"].as_str().unwrap()
    );
    let after = answer["content"][1]["text"].as_str().expect("what it was");
    assert!(after.contains(&before), "{after}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_person_is_asked_before_code_lands_unless_they_switched_that_off() {
    let mock = server(Revoked::default()).await;
    let dir = tempfile::tempdir().unwrap();
    let patch = json!({"workspace": "w-5", "path": "repos/x"});
    let mut on_a_lane = patch.clone();
    on_a_lane["lane"] = json!("fix/x");
    for (args, asks) in [
        (&["--ask", ""][..], true),
        (&["--ask", "true"][..], true),
        (&["--ask", "false"][..], false),
    ] {
        let mut h = Harness::start(dir.path(), &mock.url, args);
        let listed = h.ask("tools/list", json!({})).await;
        let tools = listed["result"]["tools"].as_array().unwrap().clone();
        for tool in &tools {
            let asked = tool["_meta"]["anthropic/requiresUserInteraction"] == true;
            let lands = LANDS.contains(&tool["name"].as_str().unwrap());
            assert_eq!(asked, asks && lands, "{tool}");
        }
        // Without a lane, code would land with nobody asked.
        let answer = h.call(MAIN, "trees.apply_patch", patch.clone()).await;
        assert_eq!(is_refused(&answer), asks, "{answer}");
        let answer = h.call(MAIN, "trees.apply_patch", on_a_lane.clone()).await;
        assert!(!is_refused(&answer), "{answer}");
        h.end().await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_refusal_that_no_new_token_changes_is_not_sent_again() {
    let mock = server(Revoked::default()).await;
    let dir = tempfile::tempdir().unwrap();
    let mut h = Harness::start(dir.path(), &mock.url, &[]);
    let forbidden = json!({"workspace": "w-5", "label": "forbidden"});
    let answer = h.call(MAIN, "lanes.get", forbidden).await;
    assert!(is_refused(&answer), "{answer}");
    assert_eq!(calls(&mock, "lanes.get").len(), 1);
    assert_eq!(calls(&mock, "tokens.exchange").len(), 1);
}

/// carbon-scm ADR-0030 D6: a server may answer short what an agent reads, and
/// never what this program reads for its own work, such as the entries of a
/// tree whose hashes it checks.
#[tokio::test(flavor = "multi_thread")]
async fn a_call_of_an_agent_takes_a_short_answer_and_the_programs_own_does_not() {
    let mock = server(Revoked::default()).await;
    let dir = tempfile::tempdir().unwrap();
    let folder = copies(dir.path());
    let args = [
        "--helpers",
        "hand",
        "--folder",
        &folder,
        "--release",
        "seats.release",
    ];
    let mut h = Harness::start(dir.path(), &mock.url, &args);
    for agent in [MAIN, "a1"] {
        let answer = h.reads(agent, "w-5").await;
        assert!(!is_refused(&answer), "{answer}");
    }
    let short = json!({"carbon-scm.com/answers": "short"});
    assert_eq!(beside(&mock, "lanes.get"), [short.clone(), short]);

    let tree = json!({"tree": "repos/x", "name": "x", "workspace": "w-5"});
    let answer = h.call(MAIN, "materialize", tree).await;
    assert!(!is_refused(&answer), "{answer}");
    h.end().await;
    for own in ["trees.materialize", "tokens.exchange", "seats.release"] {
        let sent = beside(&mock, own);
        assert!(!sent.is_empty(), "{own} was not called");
        assert!(sent.iter().all(Value::is_null), "{own}: {sent:?}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_good_token_serves_on_while_no_new_one_can_be_had() {
    // One that lasts ten seconds is due after five.
    let mock = server_whose_tokens_last(10, Revoked::default()).await;
    let dir = tempfile::tempdir().unwrap();
    let mut h = Harness::start(dir.path(), &mock.url, &[]);
    let answer = h.reads(MAIN, "w-5").await;
    assert!(!is_refused(&answer), "{answer}");
    tokio::time::sleep(Duration::from_secs(6)).await;
    for _ in 0..2 {
        let answer = h.reads(MAIN, "w-5").await;
        assert!(!is_refused(&answer), "{answer}");
    }
    // It asked once, and not again at the next call.
    assert_eq!(calls(&mock, "tokens.exchange").len(), 2);
    tokio::time::sleep(Duration::from_secs(5)).await;
    let answer = h.reads(MAIN, "w-5").await;
    assert!(is_refused(&answer), "{answer}");
}
