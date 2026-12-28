//! Which agent of Grok made a call, and in whose session it goes to the server
//! (carbon-scm spec R13.27 to R13.30): the real binary between a stand-in for
//! Grok and a stand-in server on 127.0.0.1. Every id here is made up.
//!
//! Grok gives each agent a session of its own, and says so to its hooks. It says
//! nothing about the agent with the call itself. So the hook before a call, which
//! is this binary too, puts a ticket into the call's arguments.

mod common;

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use common::{Mock, Reply, TOKEN, handler};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt as _, AsyncWriteExt as _, BufReader, Lines};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};

/// The grants of the seat for the main agent and of the one for helpers.
const LEAD: &str = "00000000-0000-4000-8000-0000000000a1";
const HAND: &str = "00000000-0000-4000-8000-0000000000a2";

/// The most bytes of an answer that Grok hands to an agent by default.
const PASSED_ON: usize = 20_000;

/// An agent: its session, and the type Grok names for a helper.
#[derive(Clone, Copy, PartialEq)]
struct Agent(&'static str, Option<&'static str>);

const COORDINATOR: Agent = Agent("00000000-0000-4000-8000-000000000001", None);
const ONE: Agent = Agent(
    "00000000-0000-4000-8000-000000000011",
    Some("general-purpose"),
);
const TWO: Agent = Agent(
    "00000000-0000-4000-8000-000000000012",
    Some("carbon:worker"),
);
/// The coordinator of a second session, which the same program may serve.
const OTHER: Agent = Agent("00000000-0000-4000-8000-000000000002", None);

const GROUNDS: &[&str] = &["--first", "cortex_ground"];

/// The server, and what it opened: the grant and the session's name by token.
struct Server {
    mock: Mock,
    opened: Arc<Mutex<HashMap<String, (String, String)>>>,
}

impl Server {
    /// A server whose grounding is `rules`.
    async fn start(rules: String) -> Self {
        let opened = Arc::new(Mutex::new(HashMap::new()));
        let tokens: Vec<String> = (1..=20).map(|n| format!("exch_{n}")).collect();
        let tokens: Vec<&str> = tokens.iter().map(String::as_str).collect();
        let takes = json!({"type": "object", "properties": {
            "workspace": {"type": "string"}, "label": {"type": "string"}}});
        let noted = opened.clone();
        let mock = Mock::builder()
            .tools(&["cortex.ground", "lanes.get", "tokens.exchange"])
            .accept(&tokens)
            .schema("cortex.ground", takes.clone())
            .schema("lanes.get", takes)
            .start(move |_, _| {
                handler(move |name, args| match name {
                    "tokens.exchange" => {
                        let text = |key: &str| args[key].as_str().unwrap().to_string();
                        let mut noted = noted.lock().unwrap();
                        let token = format!("exch_{}", noted.len() + 1);
                        noted.insert(token.clone(), (text("grant"), text("session_label")));
                        Reply::Json(json!({
                            "access_token": token,
                            "token_type": "Bearer",
                            "expires_in": 3600,
                            "grant": {"id": args["grant"], "seat": "worker"},
                            "session": {"id": token, "label": args["session_label"]}
                        }))
                    }
                    "cortex.ground" => Reply::Json(json!({"rules": rules})),
                    _ => Reply::Json(json!({"tool": name})),
                })
            })
            .await;
        Self { mock, opened }
    }

    /// Every call of the tool `name`: its arguments and the token it came under.
    fn calls(&self, name: &str) -> Vec<(Value, String)> {
        let all = self.mock.requests();
        let of_it = all.iter().filter(|r| r.body["params"]["name"] == name);
        of_it
            .map(|r| {
                let token = r.headers["authorization"].replace("Bearer ", "");
                (r.body["params"]["arguments"].clone(), token)
            })
            .collect()
    }

    /// The grant and the session the call with that `label` came under.
    fn came(&self, label: &str) -> (String, String) {
        let calls = self.calls("lanes.get");
        let (_, token) = calls.iter().find(|(a, _)| a["label"] == label).unwrap();
        self.opened.lock().unwrap()[token].clone()
    }
}

struct Grok {
    child: Child,
    to: ChildStdin,
    from: Lines<BufReader<ChildStdout>>,
    /// Answers read while waiting for another.
    early: HashMap<u64, Value>,
    n: u64,
    dir: PathBuf,
}

fn tickets(dir: &Path) -> PathBuf {
    dir.join("calls")
}

fn carbon(dir: &Path) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_carbon"));
    for k in [
        "CARBON_WORKSPACE",
        "CARBON_INSTANCE",
        "CARBON_PROFILE",
        "CARBON_SESSION",
        "CARBON_SERVER",
    ] {
        cmd.env_remove(k);
    }
    cmd.env("CARBON_TOKEN", TOKEN)
        .env("CARBON_KEYRING", "file")
        .env("CARBON_TOKEN_DIR", dir.join("tokens"))
        .env("CARBON_SYSTEMD_CREDS", "off")
        .env("CARBON_CONFIG", dir.join("config.toml"))
        .env("CARBON_CACHE_DIR", dir.join("cache"))
        .env("CARBON_SITE_URL", "http://127.0.0.1:9")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .kill_on_drop(true);
    cmd
}

/// Runs the hook with what Grok tells it. What it wrote, where it succeeded.
async fn hook(dir: &Path, said: &Value) -> Option<Value> {
    let mut cmd = carbon(dir);
    cmd.args(["mcp", "caller"]).arg(tickets(dir));
    let mut child = cmd.stderr(Stdio::null()).spawn().unwrap();
    let mut to = child.stdin.take().unwrap();
    // One that takes no input is no failure of the test.
    let _ = to.write_all(format!("{said}\n").as_bytes()).await;
    drop(to);
    let done = child.wait_with_output().await.unwrap();
    let wrote = String::from_utf8(done.stdout).unwrap();
    done.status.success().then(|| match wrote.trim() {
        "" => Value::Null,
        json => serde_json::from_str(json).unwrap(),
    })
}

/// What Grok tells the hook before `agent` calls `tool`.
fn before(agent: Agent, tool: &str, input: &Value) -> Value {
    let mut said = json!({
        "hookEventName": "pre_tool_use",
        "hook_event_name": "PreToolUse",
        "sessionId": agent.0,
        "toolName": format!("carbon__{tool}"),
        "toolUseId": "call_1_0",
        "toolInput": {"tool_name": format!("carbon__{tool}"), "tool_input": input},
        "toolInputTruncated": false,
    });
    if let Some(kind) = agent.1 {
        said["subagentType"] = json!(kind);
    }
    said
}

impl Grok {
    /// A Grok on the computer whose files are in `dir`.
    fn start(dir: &Path, server: &Server, args: &[&str]) -> Self {
        let url = &server.mock.url;
        let profile = |name: &str, grant: &str| {
            format!("[profiles.{name}]\nserver = \"{url}\"\ngrant = \"{grant}\"\n")
        };
        let profiles = profile("lead", LEAD) + &profile("hand", HAND);
        std::fs::write(dir.join("config.toml"), profiles).unwrap();
        let mut child = carbon(dir)
            .args(["--profile", "lead"])
            .args(["mcp", "proxy", "--agents", "--harness", "grok"])
            .args(["--main", "lead", "--helpers", "hand", "--tickets"])
            .arg(tickets(dir))
            .args(args)
            .spawn()
            .unwrap();
        Self {
            to: child.stdin.take().unwrap(),
            from: BufReader::new(child.stdout.take().unwrap()).lines(),
            child,
            early: HashMap::new(),
            n: 0,
            dir: dir.to_path_buf(),
        }
    }

    async fn send(&mut self, method: &str, params: Value) -> u64 {
        self.n += 1;
        let n = self.n;
        let message = json!({"jsonrpc": "2.0", "id": n, "method": method, "params": params});
        let line = format!("{message}\n");
        let sent = self.to.write_all(line.as_bytes()).await;
        sent.expect("the program still runs");
        self.to.flush().await.unwrap();
        n
    }

    async fn answer(&mut self, n: u64) -> Value {
        loop {
            if let Some(mut answer) = self.early.remove(&n) {
                return answer["result"].take();
            }
            let next = tokio::time::timeout(Duration::from_secs(20), self.from.next_line());
            let line = next.await.expect("an answer in time").unwrap();
            let line = line.expect("the program still runs");
            let answer: Value = serde_json::from_str(&line).unwrap();
            if let Some(id) = answer["id"].as_u64() {
                self.early.insert(id, answer);
            }
        }
    }

    /// A call as the program gets it. Grok says nothing about the agent.
    async fn send_call(&mut self, tool: &str, arguments: &Value) -> u64 {
        let params = json!({"name": tool, "arguments": arguments, "_meta": {"progressToken": 2}});
        self.send("tools/call", params).await
    }

    async fn call_as_it_is(&mut self, tool: &str, arguments: &Value) -> Value {
        let n = self.send_call(tool, arguments).await;
        self.answer(n).await
    }

    /// The arguments of a call once the hook has been over them.
    async fn named(&self, agent: Agent, tool: &str, input: &Value) -> Value {
        let said = hook(&self.dir, &before(agent, tool, input)).await;
        let said = said.expect("the hook succeeds");
        let all = &said["hookSpecificOutput"]["updatedInput"];
        assert_eq!(all["tool_name"], format!("carbon__{tool}"), "{said}");
        // An allow would skip the person's own prompt.
        assert!(said["decision"].is_null(), "{said}");
        assert!(said["hookSpecificOutput"]["permissionDecision"].is_null());
        all["tool_input"].clone()
    }

    async fn call(&mut self, agent: Agent, tool: &str, input: Value) -> Value {
        let arguments = self.named(agent, tool, &input).await;
        self.call_as_it_is(tool, &arguments).await
    }

    /// `agent` reads the lane `label`, which tells the call from others.
    async fn reads(&mut self, agent: Agent, label: &str) -> Value {
        self.call(agent, "lanes_get", lane(label)).await
    }

    /// `agent` reads the grounding as each answer tells it to. The answers.
    async fn grounds(&mut self, agent: Agent) -> Vec<String> {
        let mut answers = Vec::new();
        let mut input = json!({"workspace": "w-5"});
        loop {
            let answer = self.call(agent, "cortex_ground", input.clone()).await;
            assert!(!is_refused(&answer), "{answer}");
            answers.push(said(&answer).to_string());
            let Some(code) = code_in(said(&answer)) else {
                return answers;
            };
            input["code"] = json!(code);
        }
    }

    /// Grok compacts the context of `agent`. It names no type of helper here.
    async fn compacts(&self, agent: Agent) {
        let told = json!({
            "hookEventName": "post_compact",
            "hook_event_name": "PostCompact",
            "sessionId": agent.0,
            "source": "auto",
        });
        assert!(hook(&self.dir, &told).await.is_some());
    }

    /// Ends Grok, and waits until the program has ended too.
    async fn end(mut self) {
        drop(self.to);
        let ended = tokio::time::timeout(Duration::from_secs(20), self.child.wait());
        assert!(ended.await.expect("it ends in time").unwrap().success());
    }
}

fn lane(label: &str) -> Value {
    json!({"workspace": "w-5", "label": label})
}

fn said(answer: &Value) -> &str {
    answer["content"][0]["text"].as_str().unwrap_or_default()
}

fn is_refused(answer: &Value) -> bool {
    answer["isError"] == true
}

/// The code in the middle of a part.
fn code_in(part: &str) -> Option<&str> {
    let line = part.lines().find(|l| l.starts_with("[The code of part "))?;
    line.strip_suffix(".]")?.rsplit(' ').next()
}

/// All of them make the same call at once, and none is taken for another.
#[tokio::test(flavor = "multi_thread")]
async fn the_coordinator_and_two_helpers_each_have_a_session_of_their_own() {
    let server = Server::start("Be kind.".into()).await;
    let dir = tempfile::tempdir().unwrap();
    let mut grok = Grok::start(dir.path(), &server, &[]);
    let agents = [COORDINATOR, ONE, TWO, OTHER];
    let mut calls = Vec::new();
    for (at, agent) in agents.into_iter().enumerate() {
        // The coordinator calls once, `ONE` twice, and so on.
        for _ in 0..=at {
            calls.push(grok.named(agent, "lanes_get", &lane("same")).await);
        }
    }
    let mut under_way = Vec::new();
    for call in &calls {
        under_way.push(grok.send_call("lanes_get", call).await);
    }
    for n in under_way {
        let answer = grok.answer(n).await;
        assert!(!is_refused(&answer), "{answer}");
    }
    grok.end().await;

    let opened = server.opened.lock().unwrap().clone();
    let names: HashSet<&String> = opened.values().map(|(_, name)| name).collect();
    assert_eq!((opened.len(), names.len()), (4, 4), "{opened:?}");
    let mut came: HashMap<String, usize> = HashMap::new();
    for (arguments, token) in server.calls("lanes.get") {
        // The ticket stays here.
        assert_eq!(arguments, lane("same"));
        *came.entry(token).or_default() += 1;
    }
    let mut by_seat: Vec<(&str, usize)> = came
        .iter()
        .map(|(token, n)| (opened[token].0.as_str(), *n))
        .collect();
    by_seat.sort();
    assert_eq!(by_seat, [(LEAD, 1), (LEAD, 4), (HAND, 2), (HAND, 3)]);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_call_without_a_good_ticket_reaches_no_server() {
    let server = Server::start("Be kind.".into()).await;
    let dir = tempfile::tempdir().unwrap();
    let mut grok = Grok::start(dir.path(), &server, &[]);

    let good = grok.named(COORDINATOR, "lanes_get", &lane("good")).await;
    let answer = grok.call_as_it_is("lanes_get", &good).await;
    assert!(!is_refused(&answer), "{answer}");
    let ticket = good.as_object().unwrap().keys();
    let ticket = ticket.clone().find(|k| lane("")[k.as_str()].is_null());
    let ticket = ticket.expect("the hook adds one argument").clone();

    let with = |value: Value| {
        let mut call = lane("wrong");
        call[&ticket] = value;
        call
    };
    let mut changed = grok.named(ONE, "lanes_get", &lane("right")).await;
    changed["label"] = json!("wrong");
    let of_another_tool = grok.named(ONE, "cortex_ground", &lane("wrong")).await;
    for (what, tool, arguments) in [
        ("no ticket", "lanes_get", lane("wrong")),
        ("a used one", "lanes_get", good.clone()),
        ("one made up", "lanes_get", with(json!("0".repeat(32)))),
        ("a path", "lanes_get", with(json!("../config.toml"))),
        ("no text", "lanes_get", with(json!(7))),
        ("another input", "lanes_get", changed),
        ("another tool", "lanes_get", of_another_tool),
        // What only hooks of other harnesses may call.
        (
            "a name of one's own",
            "name_caller",
            json!({"id": "c1", "session": COORDINATOR.0, "agent": "", "kind": "", "input": {}}),
        ),
        (
            "a compaction",
            "compacted",
            json!({"session": COORDINATOR.0, "agent": "", "kind": ""}),
        ),
    ] {
        let answer = grok.call_as_it_is(tool, &arguments).await;
        assert!(is_refused(&answer), "{what}: {answer}");
        assert!(said(&answer).starts_with("Refused: "), "{what}: {answer}");
    }
    assert_eq!(server.calls("lanes.get").len(), 1);

    // What an agent writes in the ticket's place is not read.
    let old = good[&ticket].clone();
    let answer = grok.call(ONE, "lanes_get", with(old)).await;
    assert!(!is_refused(&answer), "{answer}");
    assert_eq!(server.came("wrong").0, HAND);
    grok.end().await;
}

/// `--check` says it before a harness starts: nobody else would.
#[tokio::test(flavor = "multi_thread")]
async fn tickets_go_with_grok_and_only_with_it() {
    let dir = tempfile::tempdir().unwrap();
    let profile = format!("[profiles.lead]\ngrant = \"{LEAD}\"\n");
    std::fs::write(dir.path().join("config.toml"), profile).unwrap();
    let folder = tickets(dir.path());
    let folder = folder.to_str().unwrap();
    let grok: &[&str] = &["--harness", "grok"];
    for (args, is_fine) in [
        ([grok, &["--tickets", folder]].concat(), true),
        (grok.to_vec(), false),
        (vec!["--tickets", folder], false),
        (vec!["--harness", "codex", "--tickets", folder], false),
        (vec!["--harness", "codex"], true),
        (Vec::new(), true),
    ] {
        let mut cmd = carbon(dir.path());
        cmd.args(["--profile", "lead", "mcp", "proxy", "--agents", "--check"]);
        let done = cmd.args(&args).stderr(Stdio::piped()).output().await;
        let done = done.unwrap();
        let why = String::from_utf8_lossy(&done.stderr);
        assert_eq!(done.status.success(), is_fine, "{args:?}: {why}");
        assert!(is_fine || why.contains("--tickets"), "{args:?}: {why}");
    }
}

/// Grok refuses a call whose hook failed. The hook needs no profile: none is
/// made here.
#[tokio::test(flavor = "multi_thread")]
async fn the_hook_fails_where_it_cannot_say_who_calls() {
    let dir = tempfile::tempdir().unwrap();
    let good = before(ONE, "lanes_get", &lane("x"));
    assert!(hook(dir.path(), &good).await.is_some());
    let without = |key: &str| {
        let mut said = good.clone();
        said.as_object_mut().unwrap().remove(key);
        said
    };
    let with = |key: &str, value: Value| {
        let mut said = good.clone();
        said[key] = value;
        said
    };
    for (what, said) in [
        ("no session", without("sessionId")),
        ("a path as session", with("sessionId", json!("../x"))),
        ("no input", without("toolInput")),
        ("input in another form", with("toolInput", lane("x"))),
        // Grok cuts long texts out of what it shows a hook.
        ("a cut input", with("toolInputTruncated", json!(true))),
        ("no word on that", without("toolInputTruncated")),
        ("another event", with("hook_event_name", json!("Stop"))),
    ] {
        assert!(hook(dir.path(), &said).await.is_none(), "{what}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn after_a_compaction_the_next_write_waits_for_the_grounding() {
    let server = Server::start("Be kind.".into()).await;
    let dir = tempfile::tempdir().unwrap();
    let mut grok = Grok::start(dir.path(), &server, GROUNDS);
    for agent in [COORDINATOR, ONE] {
        let answer = grok.reads(agent, "early").await;
        assert!(is_refused(&answer), "{answer}");
        // By the name under which Grok lists it.
        assert!(said(&answer).contains("`cortex_ground`"), "{answer}");
        grok.grounds(agent).await;
    }
    for (agent, other) in [(COORDINATOR, ONE), (ONE, COORDINATOR)] {
        let label = |what: &str| format!("{what}-{}", agent.0);
        let answer = grok.reads(agent, &label("before")).await;
        assert!(!is_refused(&answer), "{answer}");

        grok.compacts(agent).await;
        let answer = grok.reads(agent, &label("held")).await;
        assert!(is_refused(&answer), "{answer}");
        assert!(said(&answer).contains("compacted"), "{answer}");
        let answer = grok.reads(other, &label("other")).await;
        assert!(!is_refused(&answer), "{answer}");

        let answers = grok.grounds(agent).await;
        assert!(answers.concat().contains("Be kind."), "{answers:?}");
        let answer = grok.reads(agent, &label("after")).await;
        assert!(!is_refused(&answer), "{answer}");
        // The same session, so its claims are still its own.
        assert_eq!(server.came(&label("before")), server.came(&label("after")));
    }
    let calls = server.calls("lanes.get");
    let held = |(a, _): &&(Value, String)| {
        let label = a["label"].as_str().unwrap();
        label.starts_with("held") || label == "early"
    };
    assert_eq!(calls.iter().filter(held).count(), 0);
    grok.end().await;
}

/// Grok leaves out a tool whose name has a dot.
#[tokio::test(flavor = "multi_thread")]
async fn tools_are_listed_without_a_dot_and_reach_the_server_by_its_own_name() {
    let server = Server::start("Be kind.".into()).await;
    let dir = tempfile::tempdir().unwrap();
    let mut grok = Grok::start(dir.path(), &server, &[]);
    let n = grok.send("tools/list", json!({})).await;
    let listed = grok.answer(n).await;
    let tools = listed["tools"].as_array().unwrap();
    let names: Vec<&str> = tools.iter().map(|t| t["name"].as_str().unwrap()).collect();
    for name in ["cortex_ground", "lanes_get", "materialize"] {
        assert!(names.contains(&name), "{names:?}");
    }
    assert!(!names.iter().any(|n| n.contains('.')), "{names:?}");
    let answer = grok.reads(ONE, "x").await;
    assert!(!is_refused(&answer), "{answer}");
    assert_eq!(server.calls("lanes.get").len(), 1);
    grok.end().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_long_grounding_comes_in_parts_that_grok_passes_on() {
    let rules: Vec<String> = (1..=1500)
        .map(|n| format!("Rule R{n:04} says \"be kind\" and more."))
        .collect();
    let server = Server::start(rules.join("\n")).await;
    let dir = tempfile::tempdir().unwrap();
    let mut grok = Grok::start(dir.path(), &server, GROUNDS);
    let answers = grok.grounds(ONE).await;
    assert!(answers.len() > 3, "{}", answers.len());
    for part in &answers {
        // As JSON writes it, in which a quote is two bytes.
        let size = json!(part).to_string().len();
        assert!(size < PASSED_ON, "{size}");
    }
    let all = answers.concat();
    for n in [1, 400, 800, 1200, 1500] {
        assert!(all.contains(&format!("R{n:04}")), "{n}");
    }
    let answer = grok.reads(ONE, "x").await;
    assert!(!is_refused(&answer), "{answer}");
    grok.end().await;
}
