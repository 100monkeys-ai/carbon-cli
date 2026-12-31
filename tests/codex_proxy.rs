//! `carbon mcp proxy --agents` behind Codex (carbon-scm spec R13.27 to R13.31):
//! the real binary between a stand-in for Codex and a stand-in server on
//! 127.0.0.1. Every id here is made up.

mod common;

use std::collections::HashMap;
use std::path::Path;
use std::process::Stdio;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use common::{Mock, Reply, TOKEN, handler};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt as _, AsyncWriteExt as _, BufReader, Lines};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};

const LEAD: &str = "00000000-0000-4000-8000-0000000000a1";
/// A session of Codex, which is also the thread of its main agent, and the
/// threads of two helpers in it.
const ROOT: &str = "00000000-0000-4000-8000-000000000001";
const ONE: &str = "00000000-0000-4000-8000-000000000002";
const TWO: &str = "00000000-0000-4000-8000-000000000003";
/// Another session in the same Codex.
const OTHER: &str = "00000000-0000-4000-8000-000000000004";
const CODEX: &[&str] = &["--harness", "codex"];
const CODEX_GROUNDS: &[&str] = &[
    "--harness",
    "codex",
    "--first",
    "cortex.ground",
    "--before",
    "notices.ack",
];
/// The protocol under which Codex shares one program among its agents.
const NEW: &str = "2026-07-28";
const PROTOCOL: &str = "io.modelcontextprotocol/protocolVersion";

/// A server whose exchanges answer `exch_1`, `exch_2` and so on, and whose
/// `cortex.ground` answers `rules`.
async fn server(rules: String) -> Mock {
    let takes = json!({"type": "object", "properties": {
        "workspace": {"type": "string"}, "label": {"type": "string"}}});
    let tools = [
        "cortex.ground",
        "notices.ack",
        "lanes.get",
        "tokens.exchange",
    ];
    let mut builder = Mock::builder()
        .tools(&tools)
        .accept(&["exch_1", "exch_2", "exch_3", "exch_4", "exch_5", "exch_6"]);
    for tool in ["cortex.ground", "notices.ack", "lanes.get"] {
        builder = builder.schema(tool, takes.clone());
    }
    builder
        .start(move |_, _| {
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
                "cortex.ground" => Reply::Rider(
                    json!({"of": args["workspace"], "rules": rules}),
                    json!({"_notices": ["NOTE-7"]}),
                ),
                _ => Reply::Rider(json!({"tool": name}), json!({"_notices": ["NOTE-1"]})),
            })
        })
        .await
}

/// Codex: the program it started, and what it wrote.
struct Codex {
    child: Child,
    to: ChildStdin,
    from: Lines<BufReader<ChildStdout>>,
    /// Answers read while waiting for another.
    early: HashMap<u64, Value>,
    n: u64,
}

impl Codex {
    fn start(dir: &Path, url: &str, args: &[&str]) -> Self {
        let config = dir.join("config.toml");
        let profile = format!(
            "[profiles.lead]\nserver = \"{url}\"\nworkspace = \"w-home\"\ngrant = \"{LEAD}\"\n"
        );
        std::fs::write(&config, profile).unwrap();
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

    /// Sends a request as it is; answers its id.
    async fn send(&mut self, method: &str, params: Value) -> u64 {
        self.n += 1;
        let n = self.n;
        let message = json!({"jsonrpc": "2.0", "id": n, "method": method, "params": params});
        let line = format!("{message}\n");
        self.to.write_all(line.as_bytes()).await.unwrap();
        self.to.flush().await.unwrap();
        n
    }

    /// The whole message that answers request `n`.
    async fn answer(&mut self, n: u64) -> Value {
        loop {
            if let Some(answer) = self.early.remove(&n) {
                return answer;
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

    async fn ask(&mut self, method: &str, params: Value) -> Value {
        let n = self.send(method, params).await;
        self.answer(n).await
    }

    /// What a hook in the agent `thread` calls. Codex gives it no `callId`.
    async fn hook(&mut self, thread: &str, tool: &str, said: Value) -> Value {
        let meta = json!({PROTOCOL: NEW, "threadId": thread});
        let params = json!({"name": tool, "arguments": said, "_meta": meta});
        self.ask("tools/call", params).await["result"].take()
    }

    /// A call of the agent `thread`, which the hook has named; answers the
    /// request's id.
    async fn begin(&mut self, thread: &str, tool: &str, arguments: Value) -> u64 {
        let id = format!("call_{}", self.n);
        let said = json!({"id": id, "session": session_of(thread), "input": arguments});
        let named = self.hook(thread, "name_caller", said).await;
        assert_eq!(first_text(&named), "{}");
        let params = call_of(thread, &id, tool, arguments);
        self.send("tools/call", params).await
    }

    async fn call(&mut self, thread: &str, tool: &str, arguments: Value) -> Value {
        let n = self.begin(thread, tool, arguments).await;
        self.answer(n).await["result"].take()
    }

    /// The agent `thread` reads a lane in `workspace`.
    async fn reads(&mut self, thread: &str, workspace: &str) -> Value {
        let lane = json!({"workspace": workspace, "label": thread});
        self.call(thread, "lanes.get", lane).await
    }

    /// The agent `thread` grounds in `workspace`: it does what each part says
    /// until one brings no code. Answers the parts that brought one.
    async fn grounds(&mut self, thread: &str, workspace: &str) -> Vec<String> {
        let mut parts = Vec::new();
        let mut arguments = json!({"workspace": workspace});
        loop {
            let answer = self.call(thread, "cortex.ground", arguments.clone()).await;
            assert!(!is_refused(&answer), "{answer}");
            let part = first_text(&answer).to_string();
            let Some(code) = code_in(&part) else {
                return parts;
            };
            arguments["code"] = json!(code);
            parts.push(part);
        }
    }

    async fn compacted(&mut self, thread: &str) {
        let said = json!({"session": session_of(thread)});
        let answer = self.hook(thread, "compacted", said).await;
        assert_eq!(first_text(&answer), "{}");
    }

    /// Ends Codex, and waits until the program has ended too.
    async fn end(mut self) {
        drop(self.to);
        let ended = tokio::time::timeout(Duration::from_secs(20), self.child.wait());
        assert!(ended.await.expect("it ends in time").unwrap().success());
    }
}

fn session_of(thread: &str) -> &str {
    if thread == OTHER { OTHER } else { ROOT }
}

/// A call as Codex sends it.
fn call_of(thread: &str, id: &str, tool: &str, arguments: Value) -> Value {
    let meta = json!({PROTOCOL: NEW, "callId": id, "threadId": thread,
        "sessionId": session_of(thread)});
    json!({"name": tool, "arguments": arguments, "_meta": meta})
}

fn first_text(answer: &Value) -> &str {
    answer["content"][0]["text"].as_str().unwrap_or_default()
}

fn is_refused(answer: &Value) -> bool {
    answer["isError"] == true
}

/// The code that stands in a part of a long answer.
fn code_in(part: &str) -> Option<&str> {
    let (_, after) = part.split_once("[The code of part ")?;
    let (_, code) = after.split_once(" is ")?;
    code.split(".]").next()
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

/// The shape of these answers is what Codex 0.180.0 and the protocol's Rust SDK
/// read: `server/discover` in place of `initialize`, `resultType` on every
/// result, and how long a list may be kept, and for whom.
#[tokio::test(flavor = "multi_thread")]
async fn it_also_speaks_the_protocol_under_which_a_program_is_shared() {
    let mock = server(String::new()).await;
    let dir = tempfile::tempdir().unwrap();
    let mut codex = Codex::start(dir.path(), &mock.url, &[]);
    let new = json!({"_meta": {PROTOCOL: NEW}});

    let found = codex.ask("server/discover", new.clone()).await["result"].take();
    assert_eq!(found["resultType"], "complete");
    let versions = found["supportedVersions"].as_array().unwrap();
    assert!(versions.contains(&json!(NEW)), "{found}");
    assert!(versions.contains(&json!("2025-11-25")), "{found}");
    let offered = json!({"tools": {"listChanged": true}});
    assert_eq!(found["capabilities"], offered);
    let info = &found["_meta"]["io.modelcontextprotocol/serverInfo"];
    assert_eq!(info["name"], "carbon", "{found}");
    assert_eq!(found["ttlMs"], 0);
    assert_eq!(found["cacheScope"], "private");

    let listed = codex.ask("tools/list", new.clone()).await["result"].take();
    assert_eq!(listed["resultType"], "complete");
    assert_eq!(listed["ttlMs"], 0);
    assert_eq!(listed["cacheScope"], "private");
    assert_eq!(listed["tools"][0]["name"], "cortex.ground");

    // A call that is refused is a result too.
    let call = json!({"name": "lanes.get", "arguments": {}, "_meta": {PROTOCOL: NEW}});
    let refused = codex.ask("tools/call", call).await["result"].take();
    assert_eq!(refused["isError"], true, "{refused}");
    assert_eq!(refused["resultType"], "complete");

    // The newer protocol has no `ping`.
    let ping = codex.ask("ping", new).await;
    assert_eq!(ping["error"]["code"], -32601, "{ping}");

    let later = json!({"_meta": {PROTOCOL: "2099-01-01"}});
    let error = codex.ask("server/discover", later).await["error"].take();
    assert_eq!(error["code"], -32022);
    assert_eq!(error["data"]["requested"], "2099-01-01");
    let supported = error["data"]["supported"].as_array().unwrap();
    assert!(supported.contains(&json!(NEW)), "{error}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_harness_of_an_older_protocol_is_answered_as_before() {
    let mock = server(String::new()).await;
    let dir = tempfile::tempdir().unwrap();
    let mut codex = Codex::start(dir.path(), &mock.url, &[]);
    // `initialize` belongs to the older ones, whichever is asked for.
    for (asked, spoken) in [("2025-11-25", "2025-11-25"), (NEW, "2025-06-18")] {
        let version = json!({"protocolVersion": asked});
        let hello = codex.ask("initialize", version).await["result"].take();
        assert_eq!(hello["protocolVersion"], spoken);
        assert_eq!(hello["capabilities"]["tools"]["listChanged"], true);
        assert_eq!(hello["resultType"], Value::Null);
    }
    assert_eq!(codex.ask("ping", json!({})).await["result"], json!({}));
    let listed = codex.ask("tools/list", json!({})).await["result"].take();
    let fields: Vec<&String> = listed.as_object().unwrap().keys().collect();
    assert_eq!(fields, ["tools"]);
}

/// R13.27. Codex may also run two sessions through one program; their main
/// agents are two agents.
#[tokio::test(flavor = "multi_thread")]
async fn agents_that_call_at_once_each_have_a_session_of_their_own() {
    let mock = server(String::new()).await;
    let dir = tempfile::tempdir().unwrap();
    let mut codex = Codex::start(dir.path(), &mock.url, CODEX);
    let agents = [ROOT, ONE, TWO, OTHER];
    for _ in 0..2 {
        let mut under_way = Vec::new();
        for thread in agents {
            let lane = json!({"workspace": "w-5", "label": thread});
            under_way.push(codex.begin(thread, "lanes.get", lane).await);
        }
        for n in under_way {
            let answer = codex.answer(n).await["result"].take();
            assert!(!is_refused(&answer), "{answer}");
        }
    }
    codex.end().await;
    // It may be there, but has to be empty: a folder with a file in it stays.
    let _ = std::fs::remove_dir(dir.path().join("tokens"));

    let mut token_of: HashMap<String, String> = HashMap::new();
    for (token, lane) in calls(&mock, "lanes.get") {
        let thread = lane["label"].as_str().unwrap().to_string();
        let before = token_of.insert(thread, token.clone());
        assert!(before.is_none_or(|before| before == token), "{lane}");
    }
    let mut tokens: Vec<&String> = token_of.values().collect();
    tokens.sort();
    tokens.dedup();
    assert_eq!(tokens.len(), agents.len(), "{token_of:?}");

    let exchanges = calls(&mock, "tokens.exchange");
    let mut labels: Vec<&str> = exchanges
        .iter()
        .map(|(_, sent)| sent["session_label"].as_str().unwrap())
        .collect();
    labels.sort();
    labels.dedup();
    assert_eq!(labels.len(), agents.len(), "{labels:?}");
    assert_eq!(exchanges.len(), agents.len(), "{labels:?}");
    let of = |start: &str| labels.iter().filter(|l| l.starts_with(start)).count();
    assert_eq!((of("lead/main-"), of("lead/helper-")), (2, 2), "{labels:?}");

    // No token was written down: only the name of the run is kept, and that
    // file is empty.
    let tokens = std::fs::read_dir(dir.path().join("tokens"));
    assert_eq!(tokens.map_or(0, |files| files.count()), 0);
    let kept = std::fs::read_dir(dir.path().join("cache/agents")).unwrap();
    for file in kept.flatten() {
        assert_eq!(file.metadata().unwrap().len(), 0, "{file:?}");
    }
}

/// A text of about 90,000 bytes with much in it that may not be cut: letters
/// of two, three and four bytes, and what JSON writes with a backslash.
fn rules() -> String {
    let rule = |n: usize| format!("Rule {n}: \"über\" \\ 漢字 🦀\n\tand so on, for every rule.\n");
    (0..1400).map(rule).collect()
}

/// What stands in a part between what the program says around it.
fn body_of(part: &str) -> String {
    let code = code_in(part).unwrap();
    let n = part.split_once("[The code of part ").unwrap().1;
    let n = n.split_once(" is ").unwrap().0;
    let whole = part.replace(&format!("\n[The code of part {n} is {code}.]\n"), "");
    let (_, body) = whole.split_once("\n\n").unwrap();
    body.rsplit_once("\n\n").unwrap().0.to_string()
}

/// R13.30.
#[tokio::test(flavor = "multi_thread")]
async fn a_long_grounding_arrives_whole_in_parts_that_codex_passes_on() {
    let mock = server(rules()).await;
    let dir = tempfile::tempdir().unwrap();
    let mut codex = Codex::start(dir.path(), &mock.url, CODEX_GROUNDS);
    let parts = codex.grounds(ROOT, "w-5").await;
    let n = parts.len();
    assert!(n >= 3, "{n}");
    for (at, part) in parts.iter().enumerate() {
        // As JSON writes it, which is the longest a harness makes of it.
        let bytes = json!(part).to_string().len();
        assert!(bytes <= 35_000, "{bytes}");
        // How many there are, and how to go on, stands at both ends.
        let place = format!("art {} of {n}", at + 1);
        let (start, rest) = part.split_once("\n\n").unwrap();
        let (_, end) = rest.rsplit_once("\n\n").unwrap();
        for edge in [start, end] {
            assert!(edge.contains(&place), "{edge}");
            assert!(edge.contains("`cortex.ground`"), "{edge}");
            assert!(edge.contains("`code`"), "{edge}");
        }
        // The code stands in the middle, where Codex would cut.
        let before = part.find(code_in(part).unwrap()).unwrap();
        let share = before as f64 / part.len() as f64;
        assert!((0.45..0.55).contains(&share), "{share}");
    }
    let whole: String = parts.iter().map(|part| body_of(part)).collect();
    let (told, notices) = whole.rsplit_once('\n').unwrap();
    let told: Value = serde_json::from_str(told).unwrap();
    assert_eq!(told, json!({"of": "w-5", "rules": rules()}));
    assert!(notices.contains("NOTE-7"), "{notices}");

    // The server was asked once, and for nothing but the workspace.
    let asked = calls(&mock, "cortex.ground");
    assert_eq!(asked.len(), 1);
    assert_eq!(asked[0].1, json!({"workspace": "w-5"}));
    // What the agent has read it is not given again in the next workspace.
    let next = codex.grounds(ROOT, "w-6").await;
    assert_eq!(next.len(), 1);
    assert!(next[0].contains("Unchanged"), "{}", next[0]);
}

/// R13.30.
#[tokio::test(flavor = "multi_thread")]
async fn a_part_whose_code_did_not_come_back_does_not_count_as_read() {
    let mock = server(rules()).await;
    let dir = tempfile::tempdir().unwrap();
    let mut codex = Codex::start(dir.path(), &mock.url, CODEX_GROUNDS);
    let with = |more: Value| {
        let mut arguments = json!({"workspace": "w-5"});
        let more = more.as_object().unwrap().clone();
        arguments.as_object_mut().unwrap().extend(more);
        arguments
    };
    let listed = codex
        .ask("tools/list", json!({"_meta": {PROTOCOL: NEW}}))
        .await;
    let takes = &listed["result"]["tools"][0]["inputSchema"]["properties"];
    assert!(
        takes["part"].is_object() && takes["code"].is_object(),
        "{takes}"
    );

    let first = codex.call(ROOT, "cortex.ground", with(json!({}))).await;
    let first = first_text(&first).to_string();
    let code = code_in(&first).unwrap();
    // Asked for again, it is the same part with the same code.
    let again = codex
        .call(ROOT, "cortex.ground", with(json!({"part": 1})))
        .await;
    assert_eq!(first_text(&again), first);
    for wrong in [
        json!({"part": 2}),
        json!({"part": 2, "code": "BBBB-BBBB"}),
        json!({"part": 3, "code": code}),
        json!({"part": 99, "code": code}),
        json!({"part": "two"}),
    ] {
        let answer = codex.call(ROOT, "cortex.ground", with(wrong.clone())).await;
        assert!(is_refused(&answer), "{wrong}");
        assert!(code_in(first_text(&answer)).is_none(), "{wrong}");
    }

    // Every other call but a notice is refused, in one sentence, up to the
    // last code.
    let mut arguments = with(json!({"code": code}));
    let mut codes = vec![code.to_string()];
    loop {
        let answer = codex.reads(ROOT, "w-5").await;
        assert!(is_refused(&answer), "{answer}");
        let refusal = first_text(&answer);
        assert!(refusal.starts_with("Refused: "), "{refusal}");
        assert!(refusal.contains("`cortex.ground`"), "{refusal}");
        assert!(
            !refusal.contains(". ") && refusal.ends_with('.'),
            "{refusal}"
        );
        let notice = json!({"workspace": "w-5"});
        let answer = codex.call(ROOT, "notices.ack", notice).await;
        assert!(!is_refused(&answer), "{answer}");

        let answer = codex.call(ROOT, "cortex.ground", arguments.clone()).await;
        assert!(!is_refused(&answer), "{answer}");
        let Some(code) = code_in(first_text(&answer)) else {
            break;
        };
        assert!(!codes.contains(&code.to_string()), "{codes:?}");
        codes.push(code.to_string());
        arguments["code"] = json!(code);
    }
    let answer = codex.reads(ROOT, "w-5").await;
    assert!(!is_refused(&answer), "{answer}");
    // Nobody but the agent acknowledged anything (R13.31).
    assert_eq!(calls(&mock, "notices.ack").len(), codes.len());

    // Another agent's codes are its own.
    let answer = codex
        .call(ONE, "cortex.ground", with(json!({"code": codes[0]})))
        .await;
    assert!(is_refused(&answer), "{answer}");

    // After a compaction the old codes count for nothing, and all is read again.
    codex.compacted(ROOT).await;
    let answer = codex.reads(ROOT, "w-5").await;
    assert!(first_text(&answer).contains("compacted"), "{answer}");
    for code in &codes {
        let old = with(json!({"code": code}));
        let answer = codex.call(ROOT, "cortex.ground", old).await;
        assert!(is_refused(&answer), "{answer}");
    }
    let parts = codex.grounds(ROOT, "w-5").await;
    assert_eq!(parts.len(), codes.len());
    for part in &parts {
        assert!(!codes.contains(&code_in(part).unwrap().to_string()));
    }
    let answer = codex.reads(ROOT, "w-5").await;
    assert!(!is_refused(&answer), "{answer}");
}

#[tokio::test(flavor = "multi_thread")]
async fn an_error_in_place_of_the_grounding_is_no_part_of_it() {
    let mock = server(rules()).await;
    let dir = tempfile::tempdir().unwrap();
    let mut codex = Codex::start(dir.path(), &mock.url, CODEX_GROUNDS);
    let broken = json!({"workspace": "w-broken"});
    let answer = codex.call(ROOT, "cortex.ground", broken).await;
    assert!(is_refused(&answer), "{answer}");
    assert!(
        first_text(&answer).contains("no such workspace"),
        "{answer}"
    );
    let answer = codex.reads(ROOT, "w-broken").await;
    assert!(is_refused(&answer), "{answer}");
}

/// R13.28.
#[tokio::test(flavor = "multi_thread")]
async fn a_call_whose_agent_is_not_certain_reaches_no_server() {
    let mock = server(String::new()).await;
    let dir = tempfile::tempdir().unwrap();
    let mut codex = Codex::start(dir.path(), &mock.url, CODEX);
    let lane = json!({"workspace": "w-5", "label": "x"});
    let said = |id: &str| json!({"id": id, "session": ROOT, "input": lane});
    let call = |id: &str| call_of(ONE, id, "lanes.get", lane.clone());

    // No hook named it.
    let mut wrong = vec![(call("c1"), "no hook said")];

    // It has no id, or only what another harness calls one.
    let mut bare = call("c2");
    bare["_meta"].as_object_mut().unwrap().remove("callId");
    bare["_meta"]["claudecode/toolUseId"] = json!("c2");
    codex.hook(ONE, "name_caller", said("c2")).await;
    wrong.push((bare, "no id"));

    // Two agents were named for it.
    codex.hook(ONE, "name_caller", said("c3")).await;
    let again = codex.hook(TWO, "name_caller", said("c3")).await;
    assert!(is_refused(&again), "{again}");
    wrong.push((call("c3"), "named twice"));

    // The hook's message came without a thread. What it says itself about the
    // agent does not make up for that.
    let mut own = said("c4");
    own["agent"] = json!(ONE);
    own["kind"] = json!("");
    let params = json!({"name": "name_caller", "arguments": own, "_meta": {PROTOCOL: NEW}});
    let unsaid = codex.ask("tools/call", params).await["result"].take();
    assert!(is_refused(&unsaid), "{unsaid}");
    wrong.push((call("c4"), "no hook said"));

    // It was changed on its way.
    codex.hook(ONE, "name_caller", said("c5")).await;
    let mut changed = call("c5");
    changed["arguments"]["label"] = json!("y");
    wrong.push((changed, "changed this call"));

    // An agent tried to name one: its call has an id, a hook's has none.
    let forged = json!({"id": "c7", "session": ROOT, "input": lane});
    let answer = codex.call(TWO, "name_caller", forged).await;
    assert!(first_text(&answer).contains("there is no tool"), "{answer}");
    wrong.push((call("c7"), "no hook said"));

    for (params, why) in wrong {
        let answer = codex.ask("tools/call", params).await["result"].take();
        assert!(is_refused(&answer), "{why}: {answer}");
        let refusal = first_text(&answer);
        assert!(refusal.starts_with("Refused: "), "{refusal}");
        assert!(refusal.contains(why), "{why}: {refusal}");
    }
    assert!(calls(&mock, "lanes.get").is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_name_an_agent_writes_into_its_call_has_no_effect() {
    let mock = server(String::new()).await;
    let dir = tempfile::tempdir().unwrap();
    let mut codex = Codex::start(dir.path(), &mock.url, CODEX);
    let plain = json!({"workspace": "w-5", "label": "plain"});
    let mut forged = json!({"workspace": "w-5", "label": "forged", "threadId": TWO});
    forged["_meta"] = json!({"threadId": TWO, "callId": "c9"});
    for (thread, lane) in [(ONE, plain.clone()), (TWO, plain), (ONE, forged)] {
        let answer = codex.call(thread, "lanes.get", lane).await;
        assert!(!is_refused(&answer), "{answer}");
    }
    let sent = calls(&mock, "lanes.get");
    assert_ne!(sent[0].0, sent[1].0);
    assert_eq!(sent[2].0, sent[0].0, "{sent:?}");
}

/// R13.29.
#[tokio::test(flavor = "multi_thread")]
async fn a_compaction_counts_for_the_agent_it_happened_to() {
    let mock = server(String::new()).await;
    let dir = tempfile::tempdir().unwrap();
    let mut codex = Codex::start(dir.path(), &mock.url, CODEX_GROUNDS);
    for thread in [ROOT, ONE, TWO] {
        let answer = codex.reads(thread, "w-5").await;
        assert!(is_refused(&answer), "{answer}");
        codex.grounds(thread, "w-5").await;
        let answer = codex.reads(thread, "w-5").await;
        assert!(!is_refused(&answer), "{answer}");
    }
    for compacted in [ONE, ROOT] {
        codex.compacted(compacted).await;
        for thread in [ROOT, ONE, TWO] {
            let answer = codex.reads(thread, "w-5").await;
            assert_eq!(
                is_refused(&answer),
                thread == compacted,
                "{thread}: {answer}"
            );
        }
        codex.grounds(compacted, "w-5").await;
        let answer = codex.reads(compacted, "w-5").await;
        assert!(!is_refused(&answer), "{answer}");
    }
}
