//! `carbon mcp proxy --agents` (Carbon Forge ADR-0249 D1, D3, D5): the real
//! binary between a stand-in harness and a stand-in server on 127.0.0.1.

mod common;

use std::collections::HashMap;
use std::path::Path;
use std::process::Stdio;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use common::{Mock, Reply, TOKEN, handler};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt as _, AsyncReadExt as _, AsyncWriteExt as _, BufReader, Lines};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};

const LEAD: &str = "6f1c2a3b-0000-4000-8000-0000000000a1";
const HAND: &str = "6f1c2a3b-0000-4000-8000-0000000000a2";
const MAIN: &str = "";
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
];
const GROUNDING: &str = "THE WHOLE GROUNDING";

/// Tokens the server no longer takes.
type Revoked = Arc<Mutex<Vec<String>>>;

/// A server whose exchanges answer `exch_1`, `exch_2` and so on, each good for
/// an hour, and whose `lanes.get` for the lane `none` is refused with data.
async fn server(revoked: Revoked) -> Mock {
    let takes = json!({"type": "object", "properties": {"workspace": {"type": "string"}}});
    let mut builder = Mock::builder()
        .tools(TOOLS)
        .accept(&["exch_1", "exch_2", "exch_3", "exch_4"])
        .revoked(revoked);
    for tool in ["cortex.ground", "notices.ack", "lanes.get"] {
        builder = builder.schema(tool, takes.clone());
    }
    builder
        .start(|_, _| {
            let exchanged = AtomicUsize::new(0);
            handler(move |name, args| match name {
                "tokens.exchange" => {
                    let n = exchanged.fetch_add(1, Ordering::SeqCst) + 1;
                    Reply::Json(json!({
                        "access_token": format!("exch_{n}"),
                        "token_type": "Bearer",
                        "expires_in": 3600,
                        "grant": {"id": args["grant"], "seat": "worker"},
                        "session": {"id": format!("s-{n}"), "label": args["session_label"]}
                    }))
                }
                "cortex.ground" if args["workspace"] == "w-broken" => {
                    Reply::Error("no such workspace".into())
                }
                "cortex.ground" => Reply::Json(json!({"text": GROUNDING})),
                "lanes.get" if args["label"] == "none" => Reply::Rpc(
                    -32003,
                    "No lane `none`.".into(),
                    json!({"fields": {"label": "unknown"}}),
                ),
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
    n: u64,
}

impl Harness {
    fn start(dir: &Path, url: &str, args: &[&str]) -> Self {
        let config = dir.join("config.toml");
        std::fs::write(
            &config,
            format!(
                "[profiles.lead]\nserver = \"{url}\"\nworkspace = \"w-home\"\ngrant = \"{LEAD}\"\n\
                 [profiles.hand]\nserver = \"{url}\"\ngrant = \"{HAND}\"\n\
                 [profiles.person]\nserver = \"{url}\"\n"
            ),
        )
        .unwrap();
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
            n: 0,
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
            let next = tokio::time::timeout(Duration::from_secs(20), self.from.next_line());
            let line = next.await.expect("an answer in time").unwrap();
            let line = line.expect("the program still runs");
            self.wrote.push_str(&line);
            let answer: Value = serde_json::from_str(&line).unwrap();
            self.early.insert(answer["id"].as_u64().unwrap(), answer);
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
        let said = json!({"id": id, "session": "s-1", "agent": agent, "kind": kind, "input": arguments.to_string()});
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
    assert_eq!(files_in(&dir.path().join("cache")), 0);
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
