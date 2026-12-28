//! Which agent of Codex made a call, and in whose session it goes to the server
//! (carbon-scm spec R13.27 to R13.29): the real binary between a stand-in for
//! Codex and a stand-in server on 127.0.0.1. Every id here is made up.
//!
//! Codex gives each agent a thread. A main agent's thread has the id of its
//! session; a helper's, also one that a helper started, has another. Codex puts
//! both on each call, with the call's id, and the thread on each hook's message.

mod common;

use std::collections::{HashMap, HashSet};
use std::path::Path;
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

/// An agent: its session and its thread.
type Agent = (&'static str, &'static str);
const S1: &str = "00000000-0000-4000-8000-000000000001";
const S2: &str = "00000000-0000-4000-8000-000000000002";
const COORDINATOR: Agent = (S1, S1);
const ONE: Agent = (S1, "00000000-0000-4000-8000-000000000011");
const TWO: Agent = (S1, "00000000-0000-4000-8000-000000000012");
/// Started by `ONE`. Its session is the coordinator's all the same.
const NESTED: Agent = (S1, "00000000-0000-4000-8000-000000000013");
/// A second session, which may be a fork of the first: Codex gives a fork a
/// thread, and so a session, of its own.
const OTHER: Agent = (S2, S2);
const OTHERS_HELPER: Agent = (S2, "00000000-0000-4000-8000-000000000021");

const SEATS: &[&str] = &["--harness", "codex", "--main", "lead", "--helpers", "hand"];

/// The server, and what it opened: the grant and the session's name by token.
struct Server {
    mock: Mock,
    opened: Arc<Mutex<HashMap<String, (String, String)>>>,
    revoked: Arc<Mutex<Vec<String>>>,
}

impl Server {
    async fn start() -> Self {
        let opened = Arc::new(Mutex::new(HashMap::new()));
        let revoked = Arc::new(Mutex::new(Vec::new()));
        let tokens: Vec<String> = (1..=20).map(|n| format!("exch_{n}")).collect();
        let tokens: Vec<&str> = tokens.iter().map(String::as_str).collect();
        let takes = json!({"type": "object", "properties": {
            "workspace": {"type": "string"}, "label": {"type": "string"}}});
        let (noted, taken) = (opened.clone(), revoked.clone());
        let mock = Mock::builder()
            .tools(&["cortex.ground", "lanes.get", "tokens.exchange"])
            .accept(&tokens)
            .revoked(taken)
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
                    _ => Reply::Json(json!({"tool": name})),
                })
            })
            .await;
        Self {
            mock,
            opened,
            revoked,
        }
    }

    /// The token of each call of `lanes.get`, by the call's `label`.
    fn tokens(&self) -> HashMap<String, String> {
        self.mock
            .requests()
            .iter()
            .filter(|r| r.body["params"]["name"] == "lanes.get")
            .map(|r| {
                let label = r.body["params"]["arguments"]["label"].as_str().unwrap();
                let token = r.headers["authorization"].replace("Bearer ", "");
                (label.to_string(), token)
            })
            .collect()
    }

    /// The grant and the session the call with that `label` came under.
    fn came(&self, label: &str) -> (String, String) {
        self.opened.lock().unwrap()[&self.tokens()[label]].clone()
    }
}

struct Codex {
    child: Child,
    to: ChildStdin,
    from: Lines<BufReader<ChildStdout>>,
    /// Answers read while waiting for another.
    early: HashMap<u64, Value>,
    n: u64,
}

impl Codex {
    /// A Codex on the computer whose files are in `dir`.
    fn start(dir: &Path, server: &Server, args: &[&str]) -> Self {
        Self::start_with(dir, server, args, "")
    }

    /// The same, where the person's environment names `helpers`.
    fn start_with(dir: &Path, server: &Server, args: &[&str], helpers: &str) -> Self {
        let (config, url) = (dir.join("config.toml"), &server.mock.url);
        let profile = |name: &str, grant: &str| {
            format!("[profiles.{name}]\nserver = \"{url}\"\ngrant = \"{grant}\"\n")
        };
        let profiles = profile("lead", LEAD) + &profile("hand", HAND);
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
            .env("CARBON_HELPERS", helpers)
            .env("CARBON_KEYRING", "file")
            .env("CARBON_TOKEN_DIR", dir.join("tokens"))
            .env("CARBON_SYSTEMD_CREDS", "off")
            .env("CARBON_CONFIG", &config)
            .env("CARBON_CACHE_DIR", dir.join("cache"))
            .env("CARBON_SITE_URL", "http://127.0.0.1:9")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        Self {
            to: child.stdin.take().unwrap(),
            from: BufReader::new(child.stdout.take().unwrap()).lines(),
            child,
            early: HashMap::new(),
            n: 0,
        }
    }

    async fn send(&mut self, params: Value) -> u64 {
        self.n += 1;
        let n = self.n;
        let message = json!({"jsonrpc": "2.0", "id": n, "method": "tools/call", "params": params});
        let line = format!("{message}\n");
        self.to.write_all(line.as_bytes()).await.unwrap();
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

    async fn ask(&mut self, params: Value) -> Value {
        let n = self.send(params).await;
        self.answer(n).await
    }

    /// The hook before the call `id`, in the agent that makes it.
    async fn names(&mut self, agent: Agent, id: &str, input: &Value) -> Value {
        let said = json!({"id": id, "session": agent.0, "input": input});
        let hook =
            json!({"name": "name_caller", "arguments": said, "_meta": {"threadId": agent.1}});
        self.ask(hook).await
    }

    /// `agent` calls `tool`, named by the hook; answers the request's id.
    async fn begin(&mut self, agent: Agent, tool: &str, input: Value) -> u64 {
        let id = format!("exec-{}-{}", self.child.id().unwrap(), self.n);
        let named = self.names(agent, &id, &input).await;
        assert!(!is_refused(&named), "{named}");
        self.send(call_of(agent, &id, tool, &input)).await
    }

    /// `agent` reads the lane `label`, which tells the call from others.
    async fn reads(&mut self, agent: Agent, label: &str) {
        let n = self.begin(agent, "lanes.get", lane(label)).await;
        let answer = self.answer(n).await;
        assert!(!is_refused(&answer), "{label}: {answer}");
    }

    /// Ends Codex, and waits until the program has ended too.
    async fn end(mut self) {
        drop(self.to);
        let ended = tokio::time::timeout(Duration::from_secs(20), self.child.wait());
        assert!(ended.await.expect("it ends in time").unwrap().success());
    }
}

fn lane(label: &str) -> Value {
    json!({"workspace": "w-5", "label": label})
}

/// A call as Codex sends it.
fn call_of(agent: Agent, id: &str, tool: &str, input: &Value) -> Value {
    let meta = json!({"callId": id, "sessionId": agent.0, "threadId": agent.1});
    json!({"name": tool, "arguments": input, "_meta": meta})
}

fn said(answer: &Value) -> &str {
    answer["content"][0]["text"].as_str().unwrap_or_default()
}

fn is_refused(answer: &Value) -> bool {
    answer["isError"] == true
}

/// Each agent makes the same call with the same arguments, all of them under way
/// at once, three times over. Which one a request belongs to shows in how many
/// came under each token.
#[tokio::test(flavor = "multi_thread")]
async fn agents_that_make_the_same_call_at_once_are_told_apart() {
    let server = Server::start().await;
    let dir = tempfile::tempdir().unwrap();
    let mut codex = Codex::start(dir.path(), &server, SEATS);
    let agents = [COORDINATOR, ONE, TWO, NESTED];
    // The coordinator calls once in each round, `ONE` twice, and so on.
    for _ in 0..3 {
        let mut calls = Vec::new();
        for (at, agent) in agents.into_iter().enumerate() {
            for _ in 0..=at {
                let id = format!("exec-{}", calls.len() + 100 * codex.n as usize);
                let named = codex.names(agent, &id, &lane("same")).await;
                assert!(!is_refused(&named), "{named}");
                calls.push(call_of(agent, &id, "lanes.get", &lane("same")));
            }
        }
        // Named in one order, made in another.
        calls.reverse();
        let mut under_way = Vec::new();
        for call in calls {
            under_way.push(codex.send(call).await);
        }
        for n in under_way {
            let answer = codex.answer(n).await;
            assert!(!is_refused(&answer), "{answer}");
        }
    }
    codex.end().await;

    let opened = server.opened.lock().unwrap().clone();
    assert_eq!(opened.len(), agents.len(), "{opened:?}");
    let names: HashSet<&String> = opened.values().map(|(_, session)| session).collect();
    assert_eq!(names.len(), agents.len(), "{opened:?}");
    let mut came: HashMap<String, usize> = HashMap::new();
    for r in server.mock.requests() {
        if r.body["params"]["name"] == "lanes.get" {
            let token = r.headers["authorization"].replace("Bearer ", "");
            *came.entry(token).or_default() += 1;
        }
    }
    let mut by_seat: Vec<(&str, usize)> = came
        .iter()
        .map(|(token, n)| (opened[token].0.as_str(), *n))
        .collect();
    by_seat.sort();
    assert_eq!(by_seat, [(LEAD, 3), (HAND, 6), (HAND, 9), (HAND, 12)]);

    // No token was written down.
    let tokens = std::fs::read_dir(dir.path().join("tokens"));
    assert_eq!(tokens.map_or(0, |files| files.count()), 0);
    for file in std::fs::read_dir(dir.path().join("cache/agents")).unwrap() {
        assert_eq!(file.unwrap().metadata().unwrap().len(), 0);
    }
}

/// Whoever calls first, and also once a token is no longer taken.
#[tokio::test(flavor = "multi_thread")]
async fn the_coordinator_and_the_helpers_keep_to_the_seats_meant_for_them() {
    for order in [[COORDINATOR, ONE], [ONE, COORDINATOR]] {
        let server = Server::start().await;
        let dir = tempfile::tempdir().unwrap();
        let mut codex = Codex::start(dir.path(), &server, SEATS);
        for round in ["first", "renewed", "again"] {
            for agent in order {
                let is_main = agent == COORDINATOR;
                let label = format!("{round}-{is_main}");
                codex.reads(agent, &label).await;
                let (grant, session) = server.came(&label);
                assert_eq!(grant, if is_main { LEAD } else { HAND }, "{label}");
                let name = if is_main {
                    "lead/main-"
                } else {
                    "hand/helper-"
                };
                assert!(session.starts_with(name), "{label}: {session}");
                // The same session as before, under a new token.
                assert_eq!(session, server.came(&format!("first-{is_main}")).1);
            }
            // The coordinator's token first, then every one.
            let tokens = server.tokens();
            let gone: Vec<String> = match round {
                "first" => vec![tokens["first-true"].clone()],
                _ => tokens.into_values().collect(),
            };
            server.revoked.lock().unwrap().extend(gone);
        }
        assert_ne!(
            server.tokens()["first-true"],
            server.tokens()["renewed-true"]
        );
    }
}

/// A plugin of Codex cannot ask the person for a profile. The main agent has
/// the one `carbon` uses, and `CARBON_HELPERS` names that of the helpers.
#[tokio::test(flavor = "multi_thread")]
async fn the_environment_names_the_helpers_seat() {
    let codex_only: &[&str] = &["--harness", "codex"];
    for (args, helpers, seat) in [
        (codex_only, "hand", HAND),
        (codex_only, "", LEAD),
        // What the program is started with comes first.
        (SEATS, "lead", HAND),
    ] {
        let server = Server::start().await;
        let dir = tempfile::tempdir().unwrap();
        let mut codex = Codex::start_with(dir.path(), &server, args, helpers);
        codex.reads(ONE, "helper").await;
        codex.reads(COORDINATOR, "main").await;
        assert_eq!(server.came("helper").0, seat, "{args:?} {helpers}");
        assert_eq!(server.came("main").0, LEAD, "{args:?} {helpers}");
        assert_ne!(server.came("helper").1, server.came("main").1);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_new_helper_never_gets_the_session_of_one_before_it() {
    let server = Server::start().await;
    let dir = tempfile::tempdir().unwrap();
    let mut codex = Codex::start(dir.path(), &server, SEATS);
    // One after the other: the first has ended when the next begins, and one
    // is started by a helper.
    codex.reads(ONE, "one").await;
    codex.reads(TWO, "two").await;
    codex.reads(NESTED, "nested").await;
    let sessions: HashSet<String> = ["one", "two", "nested"]
        .iter()
        .map(|label| server.came(label).1)
        .collect();
    assert_eq!(sessions.len(), 3, "{sessions:?}");

    // A helper that is resumed goes on in its own, also where Codex could not
    // find out any more to which session it belonged and gives it another.
    let resumed = ("00000000-0000-4000-8000-0000000000ff", ONE.1);
    codex.reads(ONE, "resumed").await;
    codex.reads(resumed, "resumed-elsewhere").await;
    for label in ["resumed", "resumed-elsewhere"] {
        assert_eq!(server.tokens()[label], server.tokens()["one"], "{label}");
    }

    // Also in a Codex that was started again.
    codex.end().await;
    let mut codex = Codex::start(dir.path(), &server, SEATS);
    codex.reads(TWO, "two-later").await;
    codex.reads(ONE, "one-later").await;
    assert_eq!(server.came("one-later"), server.came("one"));
    assert_eq!(server.came("two-later"), server.came("two"));
}

/// A session that is resumed has the ids it had. One that is forked is another.
#[tokio::test(flavor = "multi_thread")]
async fn a_resumed_session_goes_on_in_its_own_and_a_fork_in_another() {
    let server = Server::start().await;
    let dir = tempfile::tempdir().unwrap();
    let mut codex = Codex::start(dir.path(), &server, SEATS);
    codex.reads(COORDINATOR, "before").await;
    codex.reads(OTHER, "fork").await;
    codex.reads(OTHERS_HELPER, "forks-helper").await;
    codex.reads(COORDINATOR, "resumed").await;
    codex.reads(OTHER, "fork-again").await;
    let came = |label: &str| server.came(label);
    assert_eq!(came("resumed"), came("before"));
    assert_eq!(came("fork-again"), came("fork"));
    assert_ne!(came("fork").1, came("before").1);
    // Both are main agents, and only the helper is on the helpers' seat.
    assert_eq!(
        (came("before").0, came("fork").0),
        (LEAD.into(), LEAD.into())
    );
    assert_eq!(came("forks-helper").0, HAND);
}

#[tokio::test(flavor = "multi_thread")]
async fn two_codex_at_once_on_one_computer_share_no_session() {
    let server = Server::start().await;
    let dir = tempfile::tempdir().unwrap();
    let mut first = Codex::start(dir.path(), &server, SEATS);
    first.reads(COORDINATOR, "main-1").await;
    first.reads(ONE, "helper-1").await;
    let mut second = Codex::start(dir.path(), &server, SEATS);
    second.reads(OTHER, "main-2").await;
    second.reads(OTHERS_HELPER, "helper-2").await;
    first.reads(COORDINATOR, "main-1-again").await;
    let labels = ["main-1", "helper-1", "main-2", "helper-2"];
    let sessions: HashSet<String> = labels.iter().map(|l| server.came(l).1).collect();
    assert_eq!(sessions.len(), 4, "{sessions:?}");
    assert_eq!(server.came("main-1-again"), server.came("main-1"));
}

/// R13.28: no request is made for such a call, not even for a token.
#[tokio::test(flavor = "multi_thread")]
async fn a_call_whose_agent_is_not_certain_reaches_no_server() {
    let server = Server::start().await;
    let dir = tempfile::tempdir().unwrap();
    let mut codex = Codex::start(dir.path(), &server, SEATS);
    let input = lane("x");
    let call = |agent: Agent, id: &str| call_of(agent, id, "lanes.get", &input);
    let without = |mut call: Value, key: &str| {
        call["_meta"].as_object_mut().unwrap().remove(key);
        call
    };
    let mut wrong = vec![("nobody named it", call(ONE, "c1"), "no hook said")];

    codex.names(ONE, "c2", &input).await;
    let again = codex.names(TWO, "c2", &input).await;
    assert!(is_refused(&again), "{again}");
    wrong.push(("two hooks named two agents", call(ONE, "c2"), "named twice"));

    codex.names(ONE, "c3", &input).await;
    let mut bare = without(call(ONE, "c3"), "callId");
    // Another harness's word for it is not Codex's.
    bare["_meta"]["claudecode/toolUseId"] = json!("c3");
    wrong.push(("it has no id", bare, "no id"));

    // The call comes from another agent than the one the hook ran in.
    codex.names(ONE, "c4", &input).await;
    wrong.push(("it is another's", call(TWO, "c4"), "does not fit"));
    codex.names(ONE, "c5", &input).await;
    let as_main = call(COORDINATOR, "c5");
    wrong.push(("it is the coordinator's", as_main, "does not fit"));

    // Codex no longer says which agent or session it is from.
    codex.names(ONE, "c6", &input).await;
    let no_thread = without(call(ONE, "c6"), "threadId");
    wrong.push(("it names no thread", no_thread, "does not fit"));
    codex.names(COORDINATOR, "c7", &input).await;
    let no_session = without(call(COORDINATOR, "c7"), "sessionId");
    wrong.push(("it names no session", no_session, "does not fit"));

    codex.names(ONE, "c8", &input).await;
    let mut changed = call(ONE, "c8");
    changed["arguments"]["label"] = json!("y");
    wrong.push(("it was changed", changed, "changed this call"));

    // Its id was used before, by the refused call just above.
    wrong.push(("the id is not new", call(ONE, "c8"), "used before"));

    // A hook's message that does not say enough names nobody, whatever it says
    // itself about the agent.
    let own = json!({"id": "c9", "session": S1, "agent": ONE.1, "kind": "", "input": input});
    let unfilled = json!({"id": "c9", "session": "${session_id}", "input": input});
    for (arguments, meta) in [
        (own.clone(), json!({})),
        (own, json!({"threadId": ""})),
        (unfilled, json!({"threadId": ONE.1})),
        (
            json!({"id": "c9", "input": input}),
            json!({"threadId": ONE.1}),
        ),
    ] {
        let hook = json!({"name": "name_caller", "arguments": arguments, "_meta": meta});
        let answer = codex.ask(hook).await;
        assert!(is_refused(&answer), "{answer}");
    }
    wrong.push(("the hook said too little", call(ONE, "c9"), "no hook said"));

    for (case, params, why) in wrong {
        let answer = codex.ask(params).await;
        assert!(is_refused(&answer), "{case}: {answer}");
        let refusal = said(&answer);
        assert!(refusal.starts_with("Refused: "), "{case}: {refusal}");
        assert!(refusal.contains(why), "{case}: {refusal}");
    }
    let asked: Vec<String> = server
        .mock
        .requests()
        .into_iter()
        .map(|r| r.method)
        .collect();
    assert!(asked.is_empty(), "{asked:?}");
}

/// What the model writes into a call stays in its arguments.
#[tokio::test(flavor = "multi_thread")]
async fn an_agent_cannot_pass_for_another() {
    let server = Server::start().await;
    let dir = tempfile::tempdir().unwrap();
    let mut codex = Codex::start(dir.path(), &server, SEATS);
    codex.reads(COORDINATOR, "main").await;
    codex.reads(ONE, "one").await;
    let mut forged = lane("forged");
    forged["threadId"] = json!(S1);
    forged["agent"] = json!("");
    forged["_meta"] = json!({"threadId": S1, "sessionId": S1, "callId": "c1"});
    let n = codex.begin(ONE, "lanes.get", forged).await;
    let answer = codex.answer(n).await;
    assert!(!is_refused(&answer), "{answer}");
    assert_eq!(server.came("forged"), server.came("one"));

    // It calls the hook's tool itself, to name the coordinator for its next
    // call. There is no such tool for it, and nobody is named.
    let own = json!({"id": "c2", "session": S1, "input": lane("next")});
    let n = codex.begin(ONE, "name_caller", own).await;
    let answer = codex.answer(n).await;
    assert!(said(&answer).contains("there is no tool"), "{answer}");
    let next = call_of(ONE, "c2", "lanes.get", &lane("next"));
    let answer = codex.ask(next).await;
    assert!(said(&answer).contains("no hook said"), "{answer}");
    assert!(!server.tokens().contains_key("next"));
}

/// R13.29.
#[tokio::test(flavor = "multi_thread")]
async fn a_compaction_counts_for_the_agent_it_happened_to() {
    let server = Server::start().await;
    let dir = tempfile::tempdir().unwrap();
    let grounds = [SEATS, &["--first", "cortex.ground"]].concat();
    let mut codex = Codex::start(dir.path(), &server, &grounds);
    let agents = [COORDINATOR, ONE, NESTED, OTHER];
    for compacted in [None, Some(ONE), Some(COORDINATOR)] {
        if let Some((session, thread)) = compacted {
            let hook = json!({"name": "compacted", "arguments": {"session": session},
                "_meta": {"threadId": thread}});
            let answer = codex.ask(hook).await;
            assert!(!is_refused(&answer), "{answer}");
        }
        for agent in agents {
            // At first nobody has read anything.
            let is_held = compacted.is_none_or(|compacted| compacted == agent);
            let n = codex.begin(agent, "lanes.get", lane("x")).await;
            let answer = codex.answer(n).await;
            assert_eq!(is_refused(&answer), is_held, "{agent:?}: {answer}");
            if !is_held {
                continue;
            }
            // Where the text comes in parts, a code leads to the next.
            let mut input = json!({"workspace": "w-5"});
            loop {
                let n = codex.begin(agent, "cortex.ground", input.clone()).await;
                let answer = codex.answer(n).await;
                assert!(!is_refused(&answer), "{answer}");
                let Some((_, code)) = said(&answer).split_once("[The code of part 1 is ") else {
                    break;
                };
                input["code"] = json!(code.split(".]").next());
            }
            codex.reads(agent, "y").await;
        }
    }
}
