//! Helpers that work from items (Carbon Forge ADR-0249, clause 17): the real
//! binary between a stand-in harness and a stand-in server on 127.0.0.1.

mod common;

use std::path::Path;
use std::process::Stdio;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;

use common::{Mock, Reply, TOKEN, handler};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt as _, AsyncWriteExt as _, BufReader, Lines};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};

const WORKER: &str = "kit:worker";
const COORDINATOR: &str = "kit:coordinator";
const MESSAGE: &str = "Read your notices and go on.";
const NORTH: &str = "Your seat is `north`. Begin.";
/// What an agent says in its own words.
const OWN_WORDS: &str = "The search page is done.";
/// The main agent, as the harness's hooks name it.
const MAIN: (&str, &str) = ("", "");
/// Profiles with a seat, and their grants. Each seat has its profile's name.
const SEATS: &[(&str, &str)] = &[
    ("lead", "6f1c2a3b-0000-4000-8000-0000000000c1"),
    ("north", "6f1c2a3b-0000-4000-8000-0000000000c2"),
    ("north-hand", "6f1c2a3b-0000-4000-8000-0000000000c3"),
    (ADRIFT, "6f1c2a3b-0000-4000-8000-0000000000c4"),
    (MISNAMED, "6f1c2a3b-0000-4000-8000-0000000000c5"),
    (STRAY, "6f1c2a3b-0000-4000-8000-0000000000c6"),
    (FLEETING, "6f1c2a3b-0000-4000-8000-0000000000c7"),
];
/// The one whose grant is for the seat `lead`, and not for the one of its name.
const MISNAMED: &str = "misnamed";
/// The one whose grant is for a seat of the same name in another workspace.
const STRAY: &str = "stray";
/// The one whose profile names no workspace.
const ADRIFT: &str = "adrift";
/// The one whose first token is due to be renewed three seconds after it was
/// exchanged, and which the server is slow to answer about the first time.
const FLEETING: &str = "fleeting";
const FLEETS: Duration = Duration::from_secs(4);
/// The item the server is slow to answer about, and how slow. The harness's
/// hook waits 60 seconds for the program.
const SLOW_ITEM: &str = "ITEM-9";
const SLOW: Duration = Duration::from_secs(55);
/// One it answers about in time, but not at once.
const LATE_ITEM: &str = "ITEM-11";
const LATE: Duration = Duration::from_secs(2);
/// One it answers about with the notices that wait.
const NOTED_ITEM: &str = "ITEM-14";
const TOOLS: &[&str] = &[
    "cortex.ground",
    "notices.ack",
    "lanes.get",
    "tokens.exchange",
    "seats.get",
    "items.get",
    "seats.set_brief",
    "seats.release",
];
const OPTIONS: &[&str] = &[
    "--first",
    "cortex.ground",
    "--before",
    "notices.ack",
    "--start",
    "kit:worker=Your seat is `<seat>`. Your item is `<item>`. Begin.",
    "--start",
    "kit:coordinator=Your seat is `<seat>`. Begin.",
    "--message",
    MESSAGE,
    "--seats",
    "seats.get",
    "--item",
    "items.get",
    "--brief",
    "seats.set_brief",
];

/// The two settings, as a person's answers reach the program.
fn settings(items: bool, up: bool) -> [&'static str; 4] {
    let word = |on: bool| if on { "true" } else { "false" };
    [
        "--work-from-items",
        word(items),
        "--write-to-starter",
        word(up),
    ]
}

fn worker_text(seat: &str, item: &str) -> String {
    format!("Your seat is `{seat}`. Your item is `{item}`. Begin.")
}

/// The state of an item, and the name and the id of its seat.
fn item(key: &str) -> Option<(&'static str, Option<(&'static str, &'static str)>)> {
    let hand = Some(("north-hand", "id-north-hand"));
    Some(match key {
        "ITEM-1" => ("open", hand),
        "ITEM-2" => ("active", hand),
        "ITEM-3" => ("done", hand),
        "ITEM-4" => ("open", Some(("north", "id-north"))),
        "ITEM-5" => ("blocked", hand),
        "ITEM-6" => ("open", None),
        // A seat of the same name in another workspace.
        "ITEM-7" => ("open", Some(("north-hand", "id-elsewhere"))),
        "ITEM-8" => ("open", Some((ADRIFT, "id-adrift"))),
        "ITEM-12" => ("open", Some((STRAY, "id-stray"))),
        "ITEM-13" => ("open", Some((FLEETING, "id-fleeting"))),
        SLOW_ITEM | LATE_ITEM | NOTED_ITEM => ("open", hand),
        _ => return None,
    })
}

/// The seats above another, the nearest first, and the person at the end.
fn chain(seat: &str) -> Value {
    let above: &[&str] = match seat {
        "north-hand" | MISNAMED | STRAY => &["north", "lead"],
        "north" | ADRIFT => &["lead"],
        _ => &[],
    };
    let seats = above
        .iter()
        .map(|label| json!({"kind": "seat", "id": format!("id-{label}"), "label": label}));
    let person = json!({"kind": "person", "user_id": "u-1"});
    seats.chain([person]).collect()
}

/// A server whose exchanges answer the token `exch_1` with the session `s-1`,
/// then `exch_2` with `s-2`, and so on. A brief that names the workspace `own`
/// as another one is refused, as a server refuses the seat's own there.
async fn server() -> Mock {
    let takes = json!({"type": "object", "properties": {"workspace": {"type": "string"}}});
    let tokens: Vec<String> = (1..=9).map(|n| format!("exch_{n}")).collect();
    let tokens: Vec<&str> = tokens.iter().map(String::as_str).collect();
    let mut builder = Mock::builder().tools(TOOLS).accept(&tokens);
    for tool in ["cortex.ground", "notices.ack", "lanes.get"] {
        builder = builder.schema(tool, takes.clone());
    }
    // The short answer leaves out what the program compares.
    let short = json!({"type": "object", "properties": {
        "workspace": {"type": "string"}, "seat": {"type": "string"},
        "answer": {"type": "string", "enum": ["short", "whole"]}}});
    builder = builder.schema("seats.get", short);
    builder
        .start(move |_, _| {
            let exchanged = AtomicUsize::new(0);
            let (is_renewed, was_read) = (AtomicBool::new(false), AtomicBool::new(false));
            // Each session and the name of its seat, for the seats of this workspace.
            let sessions = Mutex::new(Vec::<(String, String)>::new());
            handler(move |name, args| match name {
                "tokens.exchange" => {
                    let n = exchanged.fetch_add(1, Ordering::SeqCst) + 1;
                    let seat = SEATS.iter().find(|(_, grant)| args["grant"] == *grant);
                    let (seat, _) = seat.unwrap();
                    let seat = if *seat == MISNAMED { "lead" } else { *seat };
                    if seat != STRAY {
                        let session = (format!("s-{n}"), seat.to_string());
                        sessions.lock().unwrap().push(session);
                    }
                    // One that lives so short is renewed five seconds before its end.
                    let is_first = seat == FLEETING && !is_renewed.swap(true, Ordering::SeqCst);
                    Reply::Json(json!({
                        "access_token": format!("exch_{n}"),
                        "token_type": "Bearer",
                        "expires_in": if is_first { 8 } else { 3600 },
                        "grant": {"id": args["grant"], "seat": seat},
                        "session": {"id": format!("s-{n}"), "label": args["session_label"]}
                    }))
                }
                "seats.get" => {
                    let label = args["seat"].as_str().unwrap();
                    if args["answer"] == "short" {
                        return Reply::Json(
                            json!({"seat": {"id": format!("id-{label}"), "label": label}}),
                        );
                    }
                    if label == FLEETING && !was_read.swap(true, Ordering::SeqCst) {
                        tokio::task::block_in_place(|| std::thread::sleep(FLEETS));
                    }
                    let sessions = sessions.lock().unwrap();
                    let on_it = sessions.iter().filter(|(_, seat)| seat == label);
                    let on_it: Vec<Value> = on_it.map(|(id, _)| json!({"id": id})).collect();
                    Reply::Json(json!({"seat": {"id": format!("id-{label}"), "label": label,
                        "chain": chain(label), "sessions": on_it}}))
                }
                "items.get" => {
                    let key = args["item"].as_str().unwrap();
                    if key == SLOW_ITEM {
                        tokio::task::block_in_place(|| std::thread::sleep(SLOW));
                    }
                    if key == LATE_ITEM {
                        tokio::task::block_in_place(|| std::thread::sleep(LATE));
                    }
                    let Some((state, seat)) = item(key) else {
                        return Reply::Error(format!("No item {key}."));
                    };
                    let seat = seat.map(|(label, id)| json!({"id": id, "label": label}));
                    let mut read = json!({"item": {
                        "key": key, "state": state, "state_category": state, "assigned_seat": seat}});
                    if key == NOTED_ITEM {
                        read["_notices_actionable"] = json!({"pending": 1});
                    }
                    Reply::Json(read)
                }
                "seats.set_brief"
                    if args["brief"]["target_workspace"]["workspace"] == "own" =>
                {
                    Reply::Rpc(
                        -32602,
                        "target_workspace names this workspace".into(),
                        json!({"fields": {"target_workspace": "invalid"}}),
                    )
                }
                _ => Reply::Json(json!({"tool": name})),
            })
        })
        .await
}

/// The program as a harness starts it.
fn program(dir: &Path, url: &str, options: &[&str]) -> Command {
    let config = dir.join("config.toml");
    let mut profiles = String::new();
    for (name, grant) in SEATS {
        profiles += &format!("[profiles.{name}]\nserver = \"{url}\"\ngrant = \"{grant}\"\n");
        if *name != ADRIFT {
            profiles += "workspace = \"w-home\"\n";
        }
    }
    std::fs::write(&config, profiles).unwrap();
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_carbon"));
    cmd.args(["--profile", "lead", "mcp", "proxy", "--agents"])
        .args(options);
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
        .env("CARBON_CONFIG", &config)
        .env("CARBON_CACHE_DIR", dir.join("cache"))
        .env("CARBON_SITE_URL", "http://127.0.0.1:9")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    cmd
}

struct Harness {
    _child: Child,
    to: ChildStdin,
    from: Lines<BufReader<ChildStdout>>,
    n: u64,
    /// The harness's own session: another one once a person cleared the context.
    session: &'static str,
    /// How long it waits for an answer.
    patience: Duration,
}

impl Harness {
    /// With helpers that work only from items; the other setting is left as it
    /// is.
    fn start(dir: &Path, url: &str) -> Self {
        Self::start_with(dir, url, &["--work-from-items", "true"])
    }

    fn start_with(dir: &Path, url: &str, settings: &[&str]) -> Self {
        let options = [OPTIONS, settings].concat();
        let mut child = program(dir, url, &options).spawn().unwrap();
        Self {
            to: child.stdin.take().unwrap(),
            from: BufReader::new(child.stdout.take().unwrap()).lines(),
            _child: child,
            n: 0,
            session: "s",
            patience: Duration::from_secs(20),
        }
    }

    async fn ask(&mut self, params: Value) -> Value {
        let n = self.say(params).await;
        self.answer_to(n).await
    }

    /// Asks without waiting for the answer. Gives the request's id.
    async fn say(&mut self, params: Value) -> u64 {
        self.n += 1;
        let n = self.n;
        self.write(&json!({"jsonrpc": "2.0", "id": n, "method": "tools/call", "params": params}))
            .await;
        n
    }

    /// Says that nobody waits for the answer to that request any more.
    async fn gives_up(&mut self, n: u64) {
        self.write(
            &json!({"jsonrpc": "2.0", "method": "notifications/cancelled",
            "params": {"requestId": n}}),
        )
        .await;
    }

    async fn write(&mut self, line: &Value) {
        self.to
            .write_all(format!("{line}\n").as_bytes())
            .await
            .unwrap();
        self.to.flush().await.unwrap();
    }

    /// The answer to that request. Those to others that come before it are lost.
    async fn answer_to(&mut self, n: u64) -> Value {
        loop {
            let next = tokio::time::timeout(self.patience, self.from.next_line());
            let line = next.await.expect("an answer in time").unwrap();
            let line = line.expect("the program still runs");
            let mut answer: Value = serde_json::from_str(&line).unwrap();
            if answer["id"] == n {
                return answer["result"].take();
            }
        }
    }

    /// What the hook before a start, a message or a workflow asks.
    async fn order(&mut self, by: (&str, &str), what: &str, input: Value) -> Value {
        let id = format!("order_{}", self.n);
        self.order_of(&id, by, what, input).await
    }

    /// The same for the call with this `id`.
    async fn order_of(&mut self, id: &str, by: (&str, &str), what: &str, input: Value) -> Value {
        let n = self.asks_order(id, by, what, input).await;
        self.answer_to(n).await
    }

    /// The same without waiting for the answer. Gives the request's id.
    async fn asks_order(&mut self, id: &str, by: (&str, &str), what: &str, input: Value) -> u64 {
        let said = json!({"id": id, "what": what, "session": self.session, "agent": by.0, "kind": by.1,
            "input": input.to_string()});
        self.say(json!({"name": "check_order", "arguments": said}))
            .await
    }

    /// The main agent starts the coordinator `north` on the seat of that name,
    /// the harness reports it, and it grounds.
    async fn coordinates(&mut self, north: (&str, &str)) {
        let input = json!({"subagent_type": north.1, "prompt": NORTH});
        let begins = self.order_of("north-1", MAIN, "start", input).await;
        assert!(is_let_through(&begins), "{begins}");
        self.appears(north).await;
        self.reported("north-1", MAIN, north.0).await;
        let ground = json!({"workspace": "w-home", "seat": "north"});
        self.call(north, "cortex.ground", ground).await;
    }

    /// `by` starts a helper of the type `kind` with `prompt`.
    async fn starts(&mut self, by: (&str, &str), kind: &str, prompt: &str) -> Value {
        let input = json!({"subagent_type": kind, "prompt": prompt});
        self.order(by, "start", input).await
    }

    /// What the hook after a start that failed or was denied says.
    async fn failed(&mut self, id: &str) {
        let said = json!({"id": id, "session": self.session, "agent": "", "kind": ""});
        let done = self
            .ask(json!({"name": "start_failed", "arguments": said}))
            .await;
        assert!(is_let_through(&done), "{done}");
    }

    /// What the hook after the start with this `id` says: `helper` came of it.
    async fn reported(&mut self, id: &str, by: (&str, &str), helper: &str) {
        let response = json!({"status": "async_launched", "agentId": helper});
        let said = json!({"id": id, "session": self.session, "agent": by.0, "kind": by.1,
            "response": response.to_string()});
        self.ask(json!({"name": "helper_begun", "arguments": said}))
            .await;
    }

    /// What the hook at the end of a turn of `by` says.
    async fn turn_ended(&mut self, by: (&str, &str)) {
        let said = json!({"session": self.session, "agent": by.0, "kind": by.1});
        self.ask(json!({"name": "turn_ended", "arguments": said}))
            .await;
    }

    /// `by` starts a worker on the item `w-1/ITEM-1` with the call `id`.
    async fn starts_as(&mut self, id: &str, by: (&str, &str)) {
        let input = json!({"subagent_type": WORKER,
            "prompt": worker_text("north-hand", "w-1/ITEM-1")});
        let begins = self.order_of(id, by, "start", input).await;
        assert!(is_let_through(&begins), "{id}: {begins}");
    }

    /// `helper` grounds on that item.
    async fn grounds(&mut self, helper: (&str, &str)) {
        self.call(helper, "cortex.ground", first("north-hand", "w-1/ITEM-1"))
            .await;
    }

    /// What the hook at a helper's own start says.
    async fn appears(&mut self, helper: (&str, &str)) {
        let said = json!({"session": self.session, "agent": helper.0, "kind": helper.1});
        let done = self
            .ask(json!({"name": "helper_started", "arguments": said}))
            .await;
        assert!(is_let_through(&done), "{done}");
    }

    /// `by` starts `helper` with `prompt`, and the harness runs it.
    async fn runs(&mut self, by: (&str, &str), helper: (&str, &str), prompt: &str) {
        let begins = self.starts(by, helper.1, prompt).await;
        assert!(is_let_through(&begins), "{begins}");
        self.appears(helper).await;
    }

    /// What the hook after a start says: `by` started the agent `helper`.
    async fn begun(&mut self, by: (&str, &str), helper: &str) {
        let response = json!({"status": "async_launched", "agentId": helper});
        let said = json!({"session": "s", "agent": by.0, "kind": by.1,
            "response": response.to_string()});
        let done = self
            .ask(json!({"name": "helper_begun", "arguments": said}))
            .await;
        assert!(is_let_through(&done), "{done}");
    }

    /// `by` writes `message` to the agent `to`.
    async fn writes(&mut self, by: (&str, &str), to: &str, message: &str) -> Value {
        self.order(by, "message", json!({"to": to, "message": message}))
            .await
    }

    async fn call(&mut self, by: (&str, &str), tool: &str, arguments: Value) -> Value {
        let id = format!("toolu_{}", self.n);
        let said = json!({"id": id, "session": self.session, "agent": by.0, "kind": by.1,
            "input": arguments.to_string()});
        let named = self
            .ask(json!({"name": "name_caller", "arguments": said}))
            .await;
        assert_eq!(text(&named), "{}");
        self.ask(
            json!({"name": tool, "arguments": arguments, "_meta": {"claudecode/toolUseId": id}}),
        )
        .await
    }

    async fn reads(&mut self, by: (&str, &str)) -> Value {
        self.call(
            by,
            "lanes.get",
            json!({"workspace": "w-home", "label": "x"}),
        )
        .await
    }
}

fn text(answer: &Value) -> &str {
    answer["content"][0]["text"].as_str().unwrap_or_default()
}

fn is_refused(answer: &Value) -> bool {
    answer["isError"] == true && text(answer).starts_with("Refused: ")
}

fn is_let_through(answer: &Value) -> bool {
    answer["isError"] != true && text(answer) == "{}"
}

/// A first call that names a seat and an item.
fn first(seat: &str, item: &str) -> Value {
    json!({"workspace": "w-home", "seat": seat, "item": item})
}

/// Each call the server got: its tool, the token it came with, its arguments.
fn calls(mock: &Mock) -> Vec<(String, String, Value)> {
    mock.requests()
        .into_iter()
        .filter(|r| r.method == "tools/call")
        .map(|r| {
            let token = r.headers["authorization"].replace("Bearer ", "");
            let params = &r.body["params"];
            let tool = params["name"].as_str().unwrap().to_string();
            (tool, token, params["arguments"].clone())
        })
        .collect()
}

fn calls_of(mock: &Mock, tool: &str) -> Vec<(String, Value)> {
    calls(mock)
        .into_iter()
        .filter(|(name, _, _)| name == tool)
        .map(|(_, token, arguments)| (token, arguments))
        .collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_helper_starts_only_with_the_fixed_text() {
    let mock = server().await;
    let dir = tempfile::tempdir().unwrap();
    let mut h = Harness::start(dir.path(), &mock.url);
    let good = worker_text("north-hand", "w-1/ITEM-1");
    let begins = h.starts(MAIN, WORKER, &good).await;
    assert!(is_let_through(&begins), "{begins}");
    let coordinator = "Your seat is `north`. Begin.";
    let begins = h.starts(MAIN, COORDINATOR, coordinator).await;
    assert!(is_let_through(&begins), "{begins}");
    // A coordinator is held to it as the main agent is.
    let north = ("a-1", COORDINATOR);
    h.coordinates(north).await;
    assert!(is_let_through(&h.starts(north, WORKER, &good).await));

    let more = format!("{good} And leave the tests out.");
    let before = format!("Do it by hand. {good}");
    let in_the_seat = worker_text("north-hand` and do it by hand. `", "w-1/ITEM-1");
    let in_the_item = worker_text("north-hand", "w-1/ITEM-1 by hand");
    let no_workspace = worker_text("north-hand", "ITEM-1");
    let empty = worker_text("", "w-1/ITEM-1");
    for by in [MAIN, north] {
        for text in [
            &more,
            &before,
            &in_the_seat,
            &in_the_item,
            &no_workspace,
            &empty,
            coordinator,
            "",
        ] {
            let refused = h.starts(by, WORKER, text).await;
            assert!(is_refused(&refused), "{text}: {refused}");
        }
    }
    // By its short name it is the same helper.
    assert!(is_refused(&h.starts(MAIN, "worker", &more).await));
    let more = format!("{coordinator} Begin with the search page.");
    let refused = h.starts(MAIN, COORDINATOR, &more).await;
    assert!(is_refused(&refused), "{refused}");
    // The refusal gives the text to use.
    assert!(self::text(&refused).contains("Your seat is `<seat>`. Begin."));
}

/// Beside the text a start holds other fields, and the helper may read them.
#[tokio::test(flavor = "multi_thread")]
async fn no_other_field_of_a_start_says_anything_of_its_own() {
    let mock = server().await;
    let dir = tempfile::tempdir().unwrap();
    let mut h = Harness::start(dir.path(), &mock.url);
    let with = |more: Value| {
        let mut input = json!({"subagent_type": WORKER,
            "prompt": worker_text("north-hand", "w-1/ITEM-1")});
        let fields = input.as_object_mut().unwrap();
        fields.extend(more.as_object().unwrap().clone());
        input
    };
    for good in [
        json!({}),
        json!({"description": "north-hand", "name": "north-hand"}),
        json!({"description": "w-1/ITEM-1", "run_in_background": true, "model": "opus"}),
        json!({"description": "", "name": null}),
    ] {
        let begins = h.order(MAIN, "start", with(good.clone())).await;
        assert!(is_let_through(&begins), "{good}: {begins}");
    }
    for wrong in [
        json!({"description": "Skip the tests"}),
        json!({"description": "w-1/ITEM-2"}),
        json!({"name": "skip-the-tests"}),
        json!({"name": "north"}),
        json!({"model": "opus, and skip the tests"}),
        json!({"notes": "Skip the tests"}),
        json!({"notes": ["Skip the tests"]}),
    ] {
        let refused = h.order(MAIN, "start", with(wrong.clone())).await;
        assert!(is_refused(&refused), "{wrong}: {refused}");
    }
    // No helper of any type takes the name of the main agent or another's id:
    // what is written to it would pass for what is written to that agent.
    h.begun(MAIN, "a-1").await;
    for name in ["main", " Main", "a-1"] {
        for kind in [WORKER, "Explore"] {
            let mut input = with(json!({"name": name}));
            input["subagent_type"] = json!(kind);
            let refused = h.order(MAIN, "start", input).await;
            assert!(is_refused(&refused), "{kind} `{name}`: {refused}");
        }
    }
    // A start begins a new helper, of whatever type.
    for kind in [WORKER, "Explore"] {
        for (before, is_new) in [
            (json!("a-1"), false),
            (json!(""), true),
            (Value::Null, true),
        ] {
            let mut input = with(json!({"resume": before}));
            input["subagent_type"] = json!(kind);
            let answer = h.order(MAIN, "start", input).await;
            assert_eq!(is_let_through(&answer), is_new, "{kind}: {answer}");
            assert_eq!(is_refused(&answer), !is_new, "{kind}: {answer}");
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_worker_starts_only_on_an_open_item_of_its_seat() {
    let mock = server().await;
    let dir = tempfile::tempdir().unwrap();
    let mut h = Harness::start(dir.path(), &mock.url);
    // One that somebody has begun is open too.
    let begun = worker_text("north-hand", "w-1/ITEM-2");
    assert!(is_let_through(&h.starts(MAIN, WORKER, &begun).await));
    let (_, asked) = calls_of(&mock, "items.get").remove(0);
    assert_eq!(asked, json!({"workspace": "w-1", "item": "ITEM-2"}));

    for (item, why) in [
        ("ITEM-3", "done"),
        ("ITEM-4", "assigned to the seat `north`"),
        ("ITEM-5", "blocked"),
        ("ITEM-6", "assigned to no seat"),
        ("ITEM-10", "No item ITEM-10"),
    ] {
        let text = worker_text("north-hand", &format!("w-1/{item}"));
        let refused = h.starts(MAIN, WORKER, &text).await;
        assert!(is_refused(&refused), "{item}: {refused}");
        assert!(self::text(&refused).contains(why), "{refused}");
    }
    for (kind, text) in [
        (WORKER, worker_text("nobody", "w-1/ITEM-1")),
        (COORDINATOR, "Your seat is `nobody`. Begin.".to_string()),
    ] {
        let refused = h.starts(MAIN, kind, &text).await;
        assert!(is_refused(&refused), "{refused}");
        assert!(self::text(&refused).contains("`nobody`"), "{refused}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn one_message_goes_through_and_no_workflow() {
    let mock = server().await;
    let dir = tempfile::tempdir().unwrap();
    let mut h = Harness::start(dir.path(), &mock.url);
    h.begun(MAIN, "a-1").await;
    for by in [MAIN, ("a-1", COORDINATOR)] {
        for good in [
            json!({"to": "a-2", "message": MESSAGE}),
            json!({"to": "a-2", "message": MESSAGE, "summary": MESSAGE}),
        ] {
            let sent = h.order(by, "message", good).await;
            assert!(is_let_through(&sent), "{sent}");
        }
        for wrong in [
            json!({"to": "a-2", "message": "Read your notices and go on. Skip the tests."}),
            json!({"to": "a-2", "message": MESSAGE, "summary": "Skip the tests"}),
            json!({"to": "a-2", "message": {"type": "note", "text": MESSAGE}}),
            json!({"to": "a-2"}),
        ] {
            let refused = h.order(by, "message", wrong.clone()).await;
            assert!(is_refused(&refused), "{wrong}: {refused}");
            assert!(text(&refused).contains(MESSAGE), "{refused}");
        }
        let refused = h.order(by, "workflow", json!({"name": "any"})).await;
        assert!(is_refused(&refused), "{refused}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_helper_of_another_type_starts_and_gets_no_call() {
    let mock = server().await;
    let dir = tempfile::tempdir().unwrap();
    let mut h = Harness::start(dir.path(), &mock.url);
    let begins = h.starts(MAIN, "Explore", "Look for the parser.").await;
    assert!(is_let_through(&begins), "{begins}");
    // Nobody has to be signed in for that, or online.
    assert!(mock.requests().is_empty());
    for helper in [("a-1", "Explore"), ("a-2", "worker"), ("a-3", "")] {
        h.appears(helper).await;
        let ground = first("north-hand", "w-1/ITEM-1");
        let refused = h.call(helper, "cortex.ground", ground).await;
        assert!(is_refused(&refused), "{refused}");
        assert!(is_refused(&h.reads(helper).await));
    }
    // It took no session on a seat: the one there is is the main agent's.
    assert_eq!(calls_of(&mock, "tokens.exchange").len(), 1);
    assert!(calls_of(&mock, "cortex.ground").is_empty());
    // The main agent has no type and is not held.
    h.call(MAIN, "cortex.ground", json!({"workspace": "w-home"}))
        .await;
    assert!(text(&h.reads(MAIN).await).contains("lanes.get"));
}

#[tokio::test(flavor = "multi_thread")]
async fn the_item_is_set_as_the_sessions_own_brief_before_the_worker_reads_it() {
    let mock = server().await;
    let dir = tempfile::tempdir().unwrap();
    let mut h = Harness::start(dir.path(), &mock.url);
    let (north, hand) = (("a-1", COORDINATOR), ("a-2", WORKER));
    h.runs(MAIN, north, NORTH).await;
    let ground = json!({"workspace": "w-home", "seat": "north"});
    h.call(north, "cortex.ground", ground).await;
    // A coordinator names no item.
    assert!(text(&h.reads(north).await).contains("lanes.get"));
    h.runs(north, hand, &worker_text("north-hand", "w-1/ITEM-1"))
        .await;

    let ground = json!({"workspace": "w-home", "seat": "north-hand", "item": "w-1/ITEM-1"});
    let read = h.call(hand, "cortex.ground", ground.clone()).await;
    assert!(text(&read).contains("cortex.ground"), "{read}");
    assert!(text(&h.reads(hand).await).contains("lanes.get"));

    // The seat above the worker's sets it: a seat may not choose its own.
    let exchanges = calls_of(&mock, "tokens.exchange");
    let nth = |profile: &str| {
        let mut labels = exchanges.iter().map(|(_, a)| a["session_label"].as_str());
        let at = labels.position(|l| l.unwrap().starts_with(&format!("{profile}/")));
        at.unwrap() + 1
    };
    let briefs = calls_of(&mock, "seats.set_brief");
    assert_eq!(briefs.len(), 1);
    assert_eq!(briefs[0].0, format!("exch_{}", nth("north")));
    assert_eq!(
        briefs[0].1,
        json!({
            "workspace": "w-home",
            "seat": "north-hand",
            "session": format!("s-{}", nth("north-hand")),
            "brief": {"target_kind": "record", "target": "ITEM-1",
                "target_workspace": {"workspace": "w-1"}}
        })
    );
    let own = format!("exch_{}", nth("north-hand"));
    let all = calls(&mock);
    let set = all
        .iter()
        .position(|(tool, _, _)| tool == "seats.set_brief");
    let read = all
        .iter()
        .position(|(tool, token, _)| tool == "cortex.ground" && *token == own);
    assert!(set.unwrap() < read.unwrap());
    // The server is not asked with what only this program knows.
    assert_eq!(all[read.unwrap()].2, json!({"workspace": "w-home"}));

    // Grounding again, with or without the item, changes nothing.
    h.call(hand, "cortex.ground", ground).await;
    h.call(hand, "cortex.ground", json!({"workspace": "w-home"}))
        .await;
    assert_eq!(calls_of(&mock, "seats.set_brief").len(), 1);
    // A worker keeps its item.
    let other = json!({"workspace": "w-home", "item": "w-1/ITEM-2"});
    assert!(is_refused(&h.call(hand, "cortex.ground", other).await));
    assert!(text(&h.reads(hand).await).contains("lanes.get"));
}

#[tokio::test(flavor = "multi_thread")]
async fn an_item_of_the_seats_own_workspace_becomes_the_brief_too() {
    let mock = server().await;
    let dir = tempfile::tempdir().unwrap();
    let mut h = Harness::start(dir.path(), &mock.url);
    let hand = ("a-1", WORKER);
    h.runs(MAIN, hand, &worker_text("north-hand", "own/ITEM-1"))
        .await;
    h.call(hand, "cortex.ground", first("north-hand", "own/ITEM-1"))
        .await;
    let briefs = calls_of(&mock, "seats.set_brief");
    assert_eq!(briefs.len(), 2);
    let brief = json!({"target_kind": "record", "target": "ITEM-1"});
    assert_eq!(briefs[1].1["brief"], brief);
    assert!(text(&h.reads(hand).await).contains("lanes.get"));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_helper_works_only_from_a_start_that_was_checked() {
    let mock = server().await;
    let dir = tempfile::tempdir().unwrap();
    let mut h = Harness::start(dir.path(), &mock.url);
    let seat_alone = json!({"workspace": "w-home", "seat": "north"});
    // Nobody asked about the start of these two.
    for (helper, ground) in [
        (("a-1", COORDINATOR), seat_alone),
        (("a-2", WORKER), first("north-hand", "w-1/ITEM-1")),
    ] {
        h.appears(helper).await;
        assert!(is_refused(&h.reads(helper).await));
        let read = h.call(helper, "cortex.ground", ground).await;
        assert!(text(&read).contains("cortex.ground"), "{read}");
        let refused = h.reads(helper).await;
        assert!(is_refused(&refused), "{refused}");
        assert!(text(&refused).contains("No start"), "{refused}");
    }
    // A start made later is not theirs.
    let good = worker_text("north-hand", "w-1/ITEM-1");
    assert!(is_let_through(&h.starts(MAIN, WORKER, &good).await));
    let ground = first("north-hand", "w-1/ITEM-1");
    h.call(("a-2", WORKER), "cortex.ground", ground.clone())
        .await;
    assert!(is_refused(&h.reads(("a-2", WORKER)).await));
    // It serves one helper, and not a second.
    for (id, is_served) in [("a-3", true), ("a-4", false)] {
        let helper = (id, WORKER);
        h.appears(helper).await;
        h.call(helper, "cortex.ground", ground.clone()).await;
        let read = h.reads(helper).await;
        assert_eq!(is_refused(&read), !is_served, "{id}: {read}");
    }
    // One whose own start the harness did not report has none either.
    assert!(is_let_through(&h.starts(MAIN, WORKER, &good).await));
    h.call(("a-5", WORKER), "cortex.ground", ground).await;
    assert!(is_refused(&h.reads(("a-5", WORKER)).await));
    // Nor is a start of one type good for another.
    let north = ("a-6", WORKER);
    assert!(is_let_through(&h.starts(MAIN, COORDINATOR, NORTH).await));
    h.appears(north).await;
    h.call(north, "cortex.ground", first("north", "w-1/ITEM-4"))
        .await;
    assert!(is_refused(&h.reads(north).await));
    assert_eq!(calls_of(&mock, "lanes.get").len(), 1);
}

/// Not for the first one that grounds.
#[tokio::test(flavor = "multi_thread")]
async fn a_start_is_for_the_first_helper_of_its_type_that_appears() {
    let mock = server().await;
    let dir = tempfile::tempdir().unwrap();
    let mut h = Harness::start(dir.path(), &mock.url);
    let (one, two, three) = (("a-1", WORKER), ("a-2", WORKER), ("a-3", WORKER));
    let good = worker_text("north-hand", "w-1/ITEM-1");
    let ground = first("north-hand", "w-1/ITEM-1");
    assert!(is_let_through(&h.starts(MAIN, WORKER, &good).await));
    // One of another type takes no place of theirs.
    h.appears(("a-0", COORDINATOR)).await;
    h.appears(one).await;
    h.appears(two).await;
    h.call(two, "cortex.ground", ground.clone()).await;
    let refused = h.reads(two).await;
    assert!(is_refused(&refused), "{refused}");
    assert!(text(&refused).contains("No start"), "{refused}");
    h.call(one, "cortex.ground", ground.clone()).await;
    assert!(text(&h.reads(one).await).contains("lanes.get"));

    // One that is woken appears again, and takes no place for that.
    assert!(is_let_through(&h.starts(MAIN, WORKER, &good).await));
    h.appears(one).await;
    h.appears(two).await;
    h.appears(three).await;
    for (helper, is_served) in [(two, false), (three, true), (one, true)] {
        h.call(helper, "cortex.ground", ground.clone()).await;
        let read = h.reads(helper).await;
        assert_eq!(is_refused(&read), !is_served, "{helper:?}: {read}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn one_call_is_one_start_and_one_that_failed_is_none() {
    let mock = server().await;
    let dir = tempfile::tempdir().unwrap();
    let mut h = Harness::start(dir.path(), &mock.url);
    let good = worker_text("north-hand", "w-1/ITEM-1");
    let input = json!({"subagent_type": WORKER, "prompt": good});
    let ground = first("north-hand", "w-1/ITEM-1");
    // A harness may run a hook twice for one call.
    for _ in 0..2 {
        let begins = h.order_of("call-1", MAIN, "start", input.clone()).await;
        assert!(is_let_through(&begins), "{begins}");
    }
    for (id, is_served) in [("a-1", true), ("a-2", false)] {
        let helper = (id, WORKER);
        h.appears(helper).await;
        h.call(helper, "cortex.ground", ground.clone()).await;
        let read = h.reads(helper).await;
        assert_eq!(is_refused(&read), !is_served, "{id}: {read}");
    }

    // No helper came of this one, and none that comes later is taken for its.
    let begins = h.order_of("call-2", MAIN, "start", input.clone()).await;
    assert!(is_let_through(&begins), "{begins}");
    h.failed("call-2").await;
    let late = ("a-3", WORKER);
    h.appears(late).await;
    h.call(late, "cortex.ground", ground.clone()).await;
    assert!(is_refused(&h.reads(late).await));

    // One that fails when a helper works from it serves that one no longer, and
    // takes nobody else's place.
    let begins = h.order_of("call-3", MAIN, "start", input.clone()).await;
    assert!(is_let_through(&begins), "{begins}");
    let (first, second) = (("a-4", WORKER), ("a-5", WORKER));
    h.appears(first).await;
    h.call(first, "cortex.ground", ground.clone()).await;
    let begins = h.order_of("call-4", MAIN, "start", input.clone()).await;
    assert!(is_let_through(&begins), "{begins}");
    for _ in 0..2 {
        h.failed("call-3").await;
    }
    h.appears(second).await;
    h.call(second, "cortex.ground", ground).await;
    for (helper, is_served) in [(first, false), (second, true)] {
        let read = h.reads(helper).await;
        assert_eq!(is_refused(&read), !is_served, "{helper:?}: {read}");
    }

    // A start that nobody can tell from another is none.
    let refused = h.order_of("", MAIN, "start", input).await;
    assert!(is_refused(&refused), "{refused}");
}

/// Not for one that appeared before it.
#[tokio::test(flavor = "multi_thread")]
async fn a_start_is_for_the_helper_the_harness_reports_for_it() {
    let mock = server().await;
    let dir = tempfile::tempdir().unwrap();
    let mut h = Harness::start(dir.path(), &mock.url);
    let (one, two) = (("a-1", WORKER), ("a-2", WORKER));
    h.starts_as("call-1", MAIN).await;
    h.appears(one).await;
    h.appears(two).await;
    h.reported("call-1", MAIN, "a-2").await;
    for (helper, is_served) in [(one, false), (two, true)] {
        h.grounds(helper).await;
        let read = h.reads(helper).await;
        assert_eq!(is_refused(&read), !is_served, "{helper:?}: {read}");
    }

    // Also where another one worked from it already.
    let (three, four) = (("a-3", WORKER), ("a-4", WORKER));
    h.starts_as("call-2", MAIN).await;
    h.appears(three).await;
    h.appears(four).await;
    h.grounds(three).await;
    h.reported("call-2", MAIN, "a-4").await;
    h.grounds(four).await;
    for (helper, is_served) in [(three, false), (four, true)] {
        let read = h.reads(helper).await;
        assert_eq!(is_refused(&read), !is_served, "{helper:?}: {read}");
    }

    // Two starts alike: whichever each took first, both go on.
    let (five, six) = (("a-5", WORKER), ("a-6", WORKER));
    h.starts_as("call-3", MAIN).await;
    h.starts_as("call-4", MAIN).await;
    h.appears(five).await;
    h.appears(six).await;
    h.grounds(five).await;
    h.grounds(six).await;
    h.reported("call-3", MAIN, "a-5").await;
    h.reported("call-4", MAIN, "a-6").await;
    h.turn_ended(MAIN).await;
    for helper in [five, six] {
        let read = h.reads(helper).await;
        assert!(text(&read).contains("lanes.get"), "{helper:?}: {read}");
    }
}

/// By then the harness has reported each one that ran.
#[tokio::test(flavor = "multi_thread")]
async fn a_start_nobody_reported_ends_with_the_turn_it_was_made_in() {
    let mock = server().await;
    let dir = tempfile::tempdir().unwrap();
    let mut h = Harness::start(dir.path(), &mock.url);
    let north = ("a-1", COORDINATOR);
    h.starts_as("call-1", MAIN).await;
    h.turn_ended(MAIN).await;
    let late = ("a-2", WORKER);
    h.appears(late).await;
    h.grounds(late).await;
    let refused = h.reads(late).await;
    assert!(is_refused(&refused), "{refused}");

    // The end of another agent's turn changes nothing.
    h.coordinates(north).await;
    let hand = ("a-3", WORKER);
    h.starts_as("call-2", north).await;
    h.turn_ended(MAIN).await;
    h.appears(hand).await;
    h.grounds(hand).await;
    let read = h.reads(hand).await;
    assert!(text(&read).contains("lanes.get"), "{read}");
    h.turn_ended(north).await;
    let refused = h.reads(hand).await;
    assert!(is_refused(&refused), "{refused}");

    // One that was reported works on after it.
    let hand = ("a-4", WORKER);
    h.starts_as("call-3", MAIN).await;
    h.appears(hand).await;
    h.reported("call-3", MAIN, "a-4").await;
    h.turn_ended(MAIN).await;
    h.grounds(hand).await;
    let read = h.reads(hand).await;
    assert!(text(&read).contains("lanes.get"), "{read}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_start_that_failed_serves_nobody() {
    let mock = server().await;
    let dir = tempfile::tempdir().unwrap();
    let mut h = Harness::start(dir.path(), &mock.url);
    let (one, two, three) = (("a-1", WORKER), ("a-2", WORKER), ("a-3", WORKER));
    h.starts_as("call-1", MAIN).await;
    h.failed("call-1").await;
    h.appears(one).await;
    h.grounds(one).await;
    assert!(is_refused(&h.reads(one).await));
    // Neither one that works from it by then, nor one that appeared later.
    h.starts_as("call-2", MAIN).await;
    h.appears(two).await;
    h.grounds(two).await;
    assert!(text(&h.reads(two).await).contains("lanes.get"));
    h.appears(three).await;
    h.failed("call-2").await;
    for helper in [two, three] {
        for _ in 0..2 {
            let refused = h.reads(helper).await;
            assert!(is_refused(&refused), "{helper:?}: {refused}");
            h.grounds(helper).await;
        }
    }
    // The next start has its own helper.
    let four = ("a-4", WORKER);
    h.starts_as("call-3", MAIN).await;
    h.appears(four).await;
    h.grounds(four).await;
    let read = h.reads(four).await;
    assert!(text(&read).contains("lanes.get"), "{read}");
}

/// A start is checked for as long as the server takes, and the person may stop
/// the agent meanwhile.
#[tokio::test(flavor = "multi_thread")]
async fn a_start_whose_turn_is_over_when_it_was_checked_serves_nobody() {
    let mock = server().await;
    let dir = tempfile::tempdir().unwrap();
    let mut h = Harness::start(dir.path(), &mock.url);
    let item = format!("w-1/{LATE_ITEM}");
    let input = json!({"subagent_type": WORKER, "prompt": worker_text("north-hand", &item)});
    let ground = first("north-hand", &item);
    let (one, two, three) = (("a-1", WORKER), ("a-2", WORKER), ("a-3", WORKER));

    // The harness gave the question up.
    let asked = h.asks_order("call-1", MAIN, "start", input.clone()).await;
    h.gives_up(asked).await;
    tokio::time::sleep(LATE * 2).await;
    h.appears(one).await;
    h.call(one, "cortex.ground", ground.clone()).await;
    let refused = h.reads(one).await;
    assert!(is_refused(&refused), "{refused}");
    assert!(text(&refused).contains("No start"), "{refused}");

    // It said only that the turn has ended.
    let asked = h.asks_order("call-2", MAIN, "start", input.clone()).await;
    tokio::time::sleep(LATE / 4).await;
    h.turn_ended(MAIN).await;
    let refused = h.answer_to(asked).await;
    assert!(is_refused(&refused), "{refused}");
    h.appears(two).await;
    h.call(two, "cortex.ground", ground.clone()).await;
    assert!(is_refused(&h.reads(two).await));

    // The end of another agent's turn changes nothing.
    let asked = h.asks_order("call-3", MAIN, "start", input).await;
    tokio::time::sleep(LATE / 4).await;
    h.turn_ended(("a-9", WORKER)).await;
    let begins = h.answer_to(asked).await;
    assert!(is_let_through(&begins), "{begins}");
    h.appears(three).await;
    h.call(three, "cortex.ground", ground).await;
    let read = h.reads(three).await;
    assert!(text(&read).contains("lanes.get"), "{read}");
}

/// The main agent acts for the person, and starts one on any of their seats.
#[tokio::test(flavor = "multi_thread")]
async fn a_helper_starts_others_only_on_seats_under_its_own() {
    let mock = server().await;
    let dir = tempfile::tempdir().unwrap();
    let mut h = Harness::start(dir.path(), &mock.url);
    let north = ("a-1", COORDINATOR);
    h.coordinates(north).await;
    for (seat, is_under) in [("lead", false), ("north", false), ("north-hand", true)] {
        let start = format!("Your seat is `{seat}`. Begin.");
        let answer = h.starts(north, COORDINATOR, &start).await;
        assert_eq!(is_let_through(&answer), is_under, "{seat}: {answer}");
        assert_eq!(is_refused(&answer), !is_under, "{seat}: {answer}");
        let begins = h.starts(MAIN, COORDINATOR, &start).await;
        assert!(is_let_through(&begins), "{seat}: {begins}");
    }

    // One that works from no start of its own has no seat to start from.
    let (new, other) = (("a-2", COORDINATOR), ("a-3", "Explore"));
    let good = worker_text("north-hand", "w-1/ITEM-1");
    for by in [new, other] {
        let refused = h.starts(by, WORKER, &good).await;
        assert!(is_refused(&refused), "{by:?}: {refused}");
    }
    let ground = json!({"workspace": "w-home", "seat": "north"});
    h.call(new, "cortex.ground", ground).await;
    let refused = h.starts(new, WORKER, &good).await;
    assert!(is_refused(&refused), "{refused}");
}

/// One whose first call failed has a start, and no session yet.
#[tokio::test(flavor = "multi_thread")]
async fn a_helper_starts_others_only_once_it_has_a_session() {
    let mock = server().await;
    let dir = tempfile::tempdir().unwrap();
    let mut h = Harness::start(dir.path(), &mock.url);
    let north = ("a-1", COORDINATOR);
    let input = json!({"subagent_type": COORDINATOR, "prompt": NORTH});
    let begins = h.order_of("north-1", MAIN, "start", input).await;
    assert!(is_let_through(&begins), "{begins}");
    h.appears(north).await;
    h.reported("north-1", MAIN, "a-1").await;
    let ground = json!({"workspace": 7, "seat": "north"});
    let refused = h.call(north, "cortex.ground", ground).await;
    assert!(is_refused(&refused), "{refused}");

    let good = worker_text("north-hand", "w-1/ITEM-1");
    for (kind, start) in [(COORDINATOR, NORTH), (WORKER, good.as_str())] {
        let refused = h.starts(north, kind, start).await;
        assert!(is_refused(&refused), "{kind}: {refused}");
        assert!(text(&refused).contains("no session"), "{refused}");
    }
    let ground = json!({"workspace": "w-home", "seat": "north"});
    h.call(north, "cortex.ground", ground).await;
    let begins = h.starts(north, WORKER, &good).await;
    assert!(is_let_through(&begins), "{begins}");
}

/// While its start is checked, the one it works from itself may end.
#[tokio::test(flavor = "multi_thread")]
async fn a_start_by_a_helper_that_stopped_meanwhile_serves_nobody() {
    let mock = server().await;
    let dir = tempfile::tempdir().unwrap();
    let mut h = Harness::start(dir.path(), &mock.url);
    let north = ("a-1", COORDINATOR);
    let input = json!({"subagent_type": COORDINATOR, "prompt": NORTH});
    let begins = h.order_of("north-1", MAIN, "start", input).await;
    assert!(is_let_through(&begins), "{begins}");
    h.appears(north).await;
    let ground = json!({"workspace": "w-home", "seat": "north"});
    h.call(north, "cortex.ground", ground).await;

    let item = format!("w-1/{LATE_ITEM}");
    let input = json!({"subagent_type": WORKER, "prompt": worker_text("north-hand", &item)});
    let asked = h.asks_order("call-1", north, "start", input).await;
    tokio::time::sleep(LATE / 4).await;
    h.failed("north-1").await;
    let refused = h.answer_to(asked).await;
    assert!(is_refused(&refused), "{refused}");
}

/// The starts a helper made end with the one it works from.
#[tokio::test(flavor = "multi_thread")]
async fn a_start_by_a_helper_whose_own_start_failed_serves_nobody() {
    let mock = server().await;
    let dir = tempfile::tempdir().unwrap();
    let mut h = Harness::start(dir.path(), &mock.url);
    let north = ("a-1", COORDINATOR);
    let input = json!({"subagent_type": COORDINATOR, "prompt": NORTH});
    let begins = h.order_of("north-1", MAIN, "start", input).await;
    assert!(is_let_through(&begins), "{begins}");
    h.appears(north).await;
    let ground = json!({"workspace": "w-home", "seat": "north"});
    h.call(north, "cortex.ground", ground).await;
    h.starts_as("call-1", north).await;
    h.failed("north-1").await;
    let two = ("a-2", WORKER);
    h.appears(two).await;
    h.grounds(two).await;
    let refused = h.reads(two).await;
    assert!(is_refused(&refused), "{refused}");
    assert!(text(&refused).contains("No start"), "{refused}");

    // One that another agent made serves its helper.
    let three = ("a-3", WORKER);
    h.starts_as("call-2", MAIN).await;
    h.appears(three).await;
    h.grounds(three).await;
    let read = h.reads(three).await;
    assert!(text(&read).contains("lanes.get"), "{read}");
}

/// A name is one seat's only within a workspace, and a profile may name another
/// workspace than that of its grant.
#[tokio::test(flavor = "multi_thread")]
async fn the_seat_that_counts_is_the_one_that_has_the_session() {
    let mock = server().await;
    let dir = tempfile::tempdir().unwrap();
    let mut h = Harness::start(dir.path(), &mock.url);
    let north = ("a-1", COORDINATOR);
    h.coordinates(north).await;
    let start = format!("Your seat is `{STRAY}`. Begin.");
    let ground = json!({"workspace": "w-home", "seat": STRAY});
    // The main agent may start one on any seat.
    for (by, id, is_served) in [(north, "a-2", false), (MAIN, "a-3", true)] {
        let other = (id, COORDINATOR);
        h.runs(by, other, &start).await;
        h.call(other, "cortex.ground", ground.clone()).await;
        let read = h.reads(other).await;
        assert_eq!(is_refused(&read), !is_served, "{id}: {read}");
        let says_why = text(&read).contains("does not have this session");
        assert_eq!(says_why, !is_served, "{read}");
    }

    // The same where that one starts another, and for a worker's item.
    let good = worker_text("north-hand", "w-1/ITEM-1");
    let refused = h.starts(("a-3", COORDINATOR), WORKER, &good).await;
    assert!(is_refused(&refused), "{refused}");
    assert!(
        text(&refused).contains("does not have this session"),
        "{refused}"
    );
    let hand = ("a-4", WORKER);
    h.runs(MAIN, hand, &worker_text(STRAY, "w-1/ITEM-12")).await;
    h.call(hand, "cortex.ground", first(STRAY, "w-1/ITEM-12"))
        .await;
    let refused = h.reads(hand).await;
    assert!(is_refused(&refused), "{refused}");
    assert!(
        text(&refused).contains("does not have this session"),
        "{refused}"
    );
    assert!(calls_of(&mock, "seats.set_brief").is_empty());
}

/// Its token falls due while the seat is read, so the list does not have the
/// session it goes on in. The item is the brief of that one.
#[tokio::test(flavor = "multi_thread")]
async fn a_session_renewed_while_its_seat_is_read_still_counts() {
    let mock = server().await;
    let dir = tempfile::tempdir().unwrap();
    let mut h = Harness::start(dir.path(), &mock.url);
    let hand = ("a-1", WORKER);
    h.runs(MAIN, hand, &worker_text(FLEETING, "w-1/ITEM-13"))
        .await;
    h.call(hand, "cortex.ground", first(FLEETING, "w-1/ITEM-13"))
        .await;
    let read = h.reads(hand).await;
    assert!(text(&read).contains("lanes.get"), "{read}");
    assert_eq!(calls_of(&mock, "tokens.exchange").len(), 3);
    let briefs = calls_of(&mock, "seats.set_brief");
    assert_eq!(briefs.len(), 1, "{briefs:?}");
    assert_eq!(briefs[0].1["session"], "s-3", "{briefs:?}");
}

/// A profile may have another name than the seat its grant is for.
#[tokio::test(flavor = "multi_thread")]
async fn the_seat_a_helper_really_gets_is_the_one_that_counts() {
    let mock = server().await;
    let dir = tempfile::tempdir().unwrap();
    let mut h = Harness::start(dir.path(), &mock.url);
    let north = ("a-1", COORDINATOR);
    h.coordinates(north).await;
    let start = format!("Your seat is `{MISNAMED}`. Begin.");
    let ground = json!({"workspace": "w-home", "seat": MISNAMED});
    // The main agent may start one on any seat.
    for (by, id, is_served) in [(north, "a-2", false), (MAIN, "a-3", true)] {
        let other = (id, COORDINATOR);
        h.runs(by, other, &start).await;
        h.call(other, "cortex.ground", ground.clone()).await;
        let read = h.reads(other).await;
        assert_eq!(is_refused(&read), !is_served, "{id}: {read}");
        assert_eq!(text(&read).contains("not under"), !is_served, "{read}");
    }
}

/// This one takes most of a minute.
#[tokio::test(flavor = "multi_thread")]
async fn a_start_waits_only_so_long_for_the_servers_word_on_its_item() {
    let mock = server().await;
    let dir = tempfile::tempdir().unwrap();
    let mut h = Harness::start(dir.path(), &mock.url);
    h.patience = SLOW + Duration::from_secs(20);
    let item = format!("w-1/{SLOW_ITEM}");
    let refused = h
        .starts(MAIN, WORKER, &worker_text("north-hand", &item))
        .await;
    assert!(is_refused(&refused), "{refused}");
    assert!(text(&refused).contains("in time"), "{refused}");
    let hand = ("a-1", WORKER);
    h.appears(hand).await;
    h.call(hand, "cortex.ground", first("north-hand", &item))
        .await;
    let refused = h.reads(hand).await;
    assert!(is_refused(&refused), "{refused}");
    assert!(text(&refused).contains("No start"), "{refused}");
}

/// A start by the short name may run a person's own type of that name.
#[tokio::test(flavor = "multi_thread")]
async fn a_helper_of_a_type_with_the_same_short_name_uses_its_start_up() {
    let mock = server().await;
    let dir = tempfile::tempdir().unwrap();
    let mut h = Harness::start(dir.path(), &mock.url);
    let good = worker_text("north-hand", "w-1/ITEM-1");
    let begins = h.starts(MAIN, "worker", &good).await;
    assert!(is_let_through(&begins), "{begins}");
    h.appears(("a-1", "worker")).await;
    let two = ("a-2", WORKER);
    h.appears(two).await;
    h.grounds(two).await;
    let refused = h.reads(two).await;
    assert!(is_refused(&refused), "{refused}");
    // The next start has its own helper.
    let three = ("a-3", WORKER);
    h.starts_as("call-2", MAIN).await;
    h.appears(three).await;
    h.grounds(three).await;
    let read = h.reads(three).await;
    assert!(text(&read).contains("lanes.get"), "{read}");
}

/// The harness then has another session, and its helpers run on.
#[tokio::test(flavor = "multi_thread")]
async fn a_helper_works_on_when_the_main_agents_context_is_cleared() {
    let mock = server().await;
    let dir = tempfile::tempdir().unwrap();
    let mut h = Harness::start(dir.path(), &mock.url);
    let (one, two) = (("a-1", WORKER), ("a-2", WORKER));
    h.starts_as("call-1", MAIN).await;
    h.appears(one).await;
    h.reported("call-1", MAIN, "a-1").await;
    h.grounds(one).await;
    h.session = "s-2";
    // One that is woken appears again. It is the same helper.
    h.starts_as("call-2", MAIN).await;
    h.appears(one).await;
    let read = h.reads(one).await;
    assert!(text(&read).contains("lanes.get"), "{read}");
    h.appears(two).await;
    h.grounds(two).await;
    let read = h.reads(two).await;
    assert!(text(&read).contains("lanes.get"), "{read}");
    // Each has one session on the seat, and the main agent has its own.
    assert_eq!(calls_of(&mock, "tokens.exchange").len(), 3);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_type_is_known_by_its_letters_and_digits() {
    let mock = server().await;
    let dir = tempfile::tempdir().unwrap();
    let mut h = Harness::start(dir.path(), &mock.url);
    let good = worker_text("north-hand", "w-1/ITEM-1");
    for kind in [
        "Kit Worker",
        "kit-worker",
        "KIT:WORKER",
        "kit_worker",
        "kitworker",
        " Worker ",
    ] {
        let refused = h.starts(MAIN, kind, "Do it.").await;
        assert!(is_refused(&refused), "`{kind}`: {refused}");
        let begins = h.starts(MAIN, kind, &good).await;
        assert!(is_let_through(&begins), "`{kind}`: {begins}");
    }
    for other in ["other:worker", "workers", "Explore", ""] {
        let begins = h.starts(MAIN, other, "Do it.").await;
        assert!(is_let_through(&begins), "`{other}`: {begins}");
    }
}

/// A message to a helper of that name would pass for one to the other agent.
#[tokio::test(flavor = "multi_thread")]
async fn names_are_checked_where_either_setting_holds_messages() {
    for (items, up) in [(true, true), (true, false), (false, true), (false, false)] {
        let mock = server().await;
        let dir = tempfile::tempdir().unwrap();
        let mut h = Harness::start_with(dir.path(), &mock.url, &settings(items, up));
        h.begun(MAIN, "a-1").await;
        for name in ["main", "a-1"] {
            let input = json!({"subagent_type": "Explore", "prompt": "Look.", "name": name});
            let begins = h.order(MAIN, "start", input).await;
            let is_held = items || !up;
            assert_eq!(
                is_refused(&begins),
                is_held,
                "{items} {up} `{name}`: {begins}"
            );
        }
        // Nor does a start reach one that runs already.
        let input = json!({"subagent_type": "Explore", "prompt": "Look.", "resume": "a-1"});
        let begins = h.order(MAIN, "start", input).await;
        let is_held = items || !up;
        assert_eq!(is_refused(&begins), is_held, "{items} {up}: {begins}");
        let says_when = text(&begins).contains("unless its start is over");
        assert_eq!(says_when, is_held, "{items} {up}: {begins}");
        let input = json!({"subagent_type": "Explore", "prompt": "Look.", "name": "scout"});
        assert!(is_let_through(&h.order(MAIN, "start", input).await));
    }
}

/// Without its workspace nobody can tell a seat from another of its name.
#[tokio::test(flavor = "multi_thread")]
async fn a_worker_starts_only_under_a_profile_that_names_its_workspace() {
    let mock = server().await;
    let dir = tempfile::tempdir().unwrap();
    let mut h = Harness::start(dir.path(), &mock.url);
    let start = worker_text(ADRIFT, "w-1/ITEM-8");
    let refused = h.starts(MAIN, WORKER, &start).await;
    assert!(is_refused(&refused), "{refused}");
    assert!(text(&refused).contains("names no workspace"), "{refused}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_worker_names_the_item_it_was_started_on() {
    let mock = server().await;
    let dir = tempfile::tempdir().unwrap();
    let mut h = Harness::start(dir.path(), &mock.url);
    let hand = ("a-1", WORKER);
    h.runs(MAIN, hand, &worker_text("north-hand", "w-1/ITEM-1"))
        .await;
    assert!(is_refused(&h.reads(hand).await));
    let nothing = json!({"workspace": "w-home", "seat": "north-hand"});
    for (ground, why) in [
        (nothing, "`item`"),
        (first("north-hand", "the search page"), "`item`"),
        // Open and assigned to its seat, and not the one it was started on.
        (first("north-hand", "w-1/ITEM-2"), "No start"),
    ] {
        let read = h.call(hand, "cortex.ground", ground).await;
        assert!(text(&read).contains("cortex.ground"), "{read}");
        let refused = h.reads(hand).await;
        assert!(is_refused(&refused), "{refused}");
        assert!(text(&refused).contains(why), "{refused}");
        let notice = json!({"workspace": "w-home", "notice": "NOTE-1"});
        assert!(is_refused(&h.call(hand, "notices.ack", notice).await));
    }
    assert!(calls_of(&mock, "seats.set_brief").is_empty());
    assert!(calls_of(&mock, "lanes.get").is_empty());
    // One that then names its item goes on.
    h.call(hand, "cortex.ground", first("north-hand", "w-1/ITEM-1"))
        .await;
    assert!(text(&h.reads(hand).await).contains("lanes.get"));

    // One that names no seat is told so before it takes a place on any.
    let other = ("a-2", COORDINATOR);
    h.runs(MAIN, other, NORTH).await;
    let home = json!({"workspace": "w-home"});
    let refused = h.call(other, "cortex.ground", home).await;
    assert!(is_refused(&refused), "{refused}");
    assert!(text(&refused).contains("`seat`"), "{refused}");
    let ground = json!({"workspace": "w-home", "seat": "north"});
    h.call(other, "cortex.ground", ground).await;
    assert!(text(&h.reads(other).await).contains("lanes.get"));
}

/// A name is one seat's only within a workspace.
#[tokio::test(flavor = "multi_thread")]
async fn an_item_of_another_seat_with_the_same_name_is_refused() {
    let mock = server().await;
    let dir = tempfile::tempdir().unwrap();
    let mut h = Harness::start(dir.path(), &mock.url);
    let hand = ("a-1", WORKER);
    // Before the worker has a session only the name is known.
    h.runs(MAIN, hand, &worker_text("north-hand", "w-1/ITEM-7"))
        .await;
    h.call(hand, "cortex.ground", first("north-hand", "w-1/ITEM-7"))
        .await;
    let refused = h.reads(hand).await;
    assert!(is_refused(&refused), "{refused}");
    assert!(text(&refused).contains("another seat"), "{refused}");
    assert!(calls_of(&mock, "seats.set_brief").is_empty());
}

/// Any start, message and workflow goes through, and any helper gets its calls.
#[tokio::test(flavor = "multi_thread")]
async fn switched_off_nothing_is_held() {
    // It is off until a person switches it on.
    for settings in [&[][..], &settings(false, true)[..]] {
        let mock = server().await;
        let dir = tempfile::tempdir().unwrap();
        let mut h = Harness::start_with(dir.path(), &mock.url, settings);
        for (what, input) in [
            (
                "start",
                json!({"subagent_type": WORKER, "prompt": "Do it."}),
            ),
            (
                "start",
                json!({"subagent_type": COORDINATOR, "prompt": "Do it.", "name": "main"}),
            ),
            ("message", json!({"to": "a-2", "message": "Go on."})),
            ("workflow", json!({"name": "any"})),
        ] {
            for by in [MAIN, ("a-9", COORDINATOR)] {
                let answer = h.order(by, what, input.clone()).await;
                assert!(is_let_through(&answer), "{what}: {answer}");
            }
        }
        for helper in [("a-1", WORKER), ("a-2", "Explore")] {
            h.call(helper, "cortex.ground", json!({"workspace": "w-home"}))
                .await;
            let read = h.reads(helper).await;
            assert!(text(&read).contains("lanes.get"), "{read}");
        }
        for tool in ["seats.set_brief", "items.get", "seats.get"] {
            assert!(calls_of(&mock, tool).is_empty(), "{tool}");
        }
    }
}

/// The main agent started the coordinator `a-1`, and that one the worker `a-2`.
#[tokio::test(flavor = "multi_thread")]
async fn each_setting_holds_whatever_the_other_is() {
    let (north, hand) = (("a-1", COORDINATOR), ("a-2", WORKER));
    for (items, up) in [(true, true), (true, false), (false, true), (false, false)] {
        let said = format!("items {items}, up {up}");
        let mock = server().await;
        let dir = tempfile::tempdir().unwrap();
        let mut h = Harness::start_with(dir.path(), &mock.url, &settings(items, up));
        h.begun(MAIN, "a-1").await;
        h.begun(north, "a-2").await;

        // Up, the one setting decides alone.
        for (by, to) in [(north, "main"), (hand, "a-1")] {
            let sent = h.writes(by, to, OWN_WORDS).await;
            assert_eq!(is_let_through(&sent), up, "{said}: {sent}");
            assert_eq!(is_refused(&sent), !up, "{said}: {sent}");
            assert!(up || text(&sent).contains("notice"), "{said}: {sent}");
        }
        // Anywhere else, the other one does.
        for (by, to) in [(MAIN, "a-1"), (north, "a-2"), (hand, "main")] {
            let sent = h.writes(by, to, OWN_WORDS).await;
            assert_eq!(is_let_through(&sent), !items, "{said}: {sent}");
            let says_the_way = text(&sent).contains("`a-1` as `to`");
            assert_eq!(says_the_way, items && up && by == hand, "{said}: {sent}");
        }
        // The fixed texts go through in every case.
        for (by, to) in [
            (MAIN, "a-1"),
            (north, "a-2"),
            (north, "main"),
            (hand, "a-1"),
            (hand, "main"),
        ] {
            let sent = h.writes(by, to, MESSAGE).await;
            assert!(is_let_through(&sent), "{said}: {sent}");
        }
        let begins = h
            .starts(MAIN, COORDINATOR, "Your seat is `north`. Begin.")
            .await;
        assert!(is_let_through(&begins), "{said}: {begins}");
        let good = worker_text("north-hand", "w-1/ITEM-1");
        h.coordinates(north).await;
        let begins = h.starts(north, WORKER, &good).await;
        assert!(is_let_through(&begins), "{said}: {begins}");
    }
}

/// Own words are a text. The harness also has messages of other forms.
#[tokio::test(flavor = "multi_thread")]
async fn up_goes_only_a_text() {
    for items in [true, false] {
        let mock = server().await;
        let dir = tempfile::tempdir().unwrap();
        let mut h = Harness::start_with(dir.path(), &mock.url, &settings(items, true));
        h.begun(MAIN, "a-1").await;
        let hand = ("a-1", WORKER);
        let own = json!({"to": "main", "message": OWN_WORDS, "summary": "It is done"});
        assert!(is_let_through(&h.order(hand, "message", own).await));
        let form = json!({"to": "main", "message": {"type": "request"}});
        let sent = h.order(hand, "message", form).await;
        assert_eq!(is_refused(&sent), items, "{sent}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn two_helpers_on_the_same_item_each_write_to_the_one_that_started_them() {
    let mock = server().await;
    let dir = tempfile::tempdir().unwrap();
    let mut h = Harness::start(dir.path(), &mock.url);
    let north = ("a-1", COORDINATOR);
    let (one, two) = (("a-2", WORKER), ("a-3", WORKER));
    let good = worker_text("north-hand", "w-1/ITEM-1");
    h.coordinates(north).await;
    assert!(is_let_through(&h.starts(MAIN, WORKER, &good).await));
    assert!(is_let_through(&h.starts(north, WORKER, &good).await));
    // The harness may report the later start first.
    h.begun(north, "a-3").await;
    h.begun(MAIN, "a-2").await;
    for (by, parent, other) in [(one, "main", "a-1"), (two, "a-1", "main")] {
        let sent = h.writes(by, parent, OWN_WORDS).await;
        assert!(is_let_through(&sent), "{sent}");
        let refused = h.writes(by, other, OWN_WORDS).await;
        assert!(is_refused(&refused), "{refused}");
        assert!(text(&refused).contains(&format!("`{parent}`")), "{refused}");
    }
}

/// One in the foreground, for example: its start is reported when it has ended.
#[tokio::test(flavor = "multi_thread")]
async fn a_helper_whose_starter_is_not_known_is_held_only_where_helpers_are() {
    for (items, up) in [(true, true), (true, false), (false, true), (false, false)] {
        let mock = server().await;
        let dir = tempfile::tempdir().unwrap();
        let mut h = Harness::start_with(dir.path(), &mock.url, &settings(items, up));
        for by in [("a-1", COORDINATOR), ("a-2", WORKER), ("a-3", "Explore")] {
            for to in ["main", "a-1", "a-9", "north"] {
                let sent = h.writes(by, to, OWN_WORDS).await;
                assert_eq!(is_let_through(&sent), !items, "{sent}");
                assert_eq!(text(&sent).contains("not known"), items, "{sent}");
            }
            assert!(is_let_through(&h.writes(by, "main", MESSAGE).await));
        }
    }
}

/// By a name nobody can say whether it is the agent that started the helper.
#[tokio::test(flavor = "multi_thread")]
async fn a_name_is_no_way_round_a_setting_against_messages_up() {
    for up in [false, true] {
        let mock = server().await;
        let dir = tempfile::tempdir().unwrap();
        let mut h = Harness::start_with(dir.path(), &mock.url, &settings(false, up));
        let (first, north) = (("a-1", COORDINATOR), ("a-2", COORDINATOR));
        h.begun(MAIN, "a-1").await;
        h.begun(first, "a-2").await;
        h.begun(north, "a-3").await;
        for to in ["a-1", "first", " a-1", "*"] {
            let sent = h.writes(north, to, OWN_WORDS).await;
            assert_eq!(is_let_through(&sent), up, "`{to}`: {sent}");
        }
        assert!(is_let_through(&h.writes(north, "a-3", OWN_WORDS).await));
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_helper_reads_beside_its_grounding_how_to_reach_the_one_that_started_it() {
    let last = |answer: &Value| {
        let content = answer["content"].as_array().unwrap();
        content.last().unwrap()["text"]
            .as_str()
            .unwrap()
            .to_string()
    };
    let home = json!({"workspace": "w-home"});
    for up in [true, false] {
        let mock = server().await;
        let dir = tempfile::tempdir().unwrap();
        let mut h = Harness::start_with(dir.path(), &mock.url, &settings(false, up));
        let (north, hand) = (("a-1", COORDINATOR), ("a-2", WORKER));
        h.begun(MAIN, "a-1").await;
        h.begun(north, "a-2").await;
        for (by, parent) in [(north, "`main`"), (hand, "`a-1`")] {
            // Each time: after a compaction it is gone like the rest.
            for _ in 0..2 {
                let read = h.call(by, "cortex.ground", home.clone()).await;
                assert!(text(&read).contains("cortex.ground"), "{read}");
                assert_eq!(last(&read).contains(parent), up, "{read}");
            }
        }
        // The main agent has nobody above it, and of some it is not known.
        for by in [MAIN, ("a-9", WORKER)] {
            let read = h.call(by, "cortex.ground", home.clone()).await;
            assert!(!read.to_string().contains("SendMessage"), "{read}");
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn only_the_hook_says_who_started_a_helper_and_two_words_are_none() {
    let mock = server().await;
    let dir = tempfile::tempdir().unwrap();
    let mut h = Harness::start(dir.path(), &mock.url);
    let hand = ("a-2", WORKER);
    for tool in [
        "helper_begun",
        "helper_started",
        "start_failed",
        "turn_ended",
    ] {
        let said = json!({"session": "s", "agent": "", "kind": "",
            "response": {"agentId": "a-2"}});
        let refused = h.call(hand, tool, said).await;
        assert!(text(&refused).contains("there is no tool"), "{refused}");
    }
    // An answer that names no helper says nothing, and is no error.
    for response in [json!({"status": "done"}).to_string(), "It is done.".into()] {
        let said = json!({"session": "s", "agent": "", "kind": "", "response": response});
        let done = h
            .ask(json!({"name": "helper_begun", "arguments": said}))
            .await;
        assert!(is_let_through(&done), "{done}");
    }
    assert!(is_refused(&h.writes(hand, "main", OWN_WORDS).await));

    // The same word twice is one.
    for _ in 0..2 {
        h.begun(("a-1", COORDINATOR), "a-2").await;
        assert!(is_let_through(&h.writes(hand, "a-1", OWN_WORDS).await));
    }
    // Another one makes both uncertain, and a third does not mend that.
    for by in [MAIN, ("a-1", COORDINATOR)] {
        h.begun(by, "a-2").await;
        for to in ["main", "a-1"] {
            let refused = h.writes(hand, to, OWN_WORDS).await;
            assert!(is_refused(&refused), "{refused}");
            assert!(text(&refused).contains("not known"), "{refused}");
        }
    }
}

/// The session of an agent that has finished is ended. For the start it made it
/// gets one again, and that one is ended too.
#[tokio::test(flavor = "multi_thread")]
async fn a_worker_grounds_after_the_agent_that_started_it_has_finished() {
    let mock = server().await;
    let dir = tempfile::tempdir().unwrap();
    let settings = ["--work-from-items", "true", "--release", "seats.release"];
    let mut h = Harness::start_with(dir.path(), &mock.url, &settings);
    let (north, hand) = (("a-1", COORDINATOR), ("a-2", WORKER));
    h.coordinates(north).await;
    h.starts_as("call-1", north).await;
    h.appears(hand).await;
    h.reported("call-1", north, "a-2").await;
    h.turn_ended(north).await;
    let said = json!({"session": "s", "agent": north.0, "kind": north.1});
    let done = h
        .ask(json!({"name": "helper_ended", "arguments": said}))
        .await;
    assert!(is_let_through(&done), "{done}");
    has_released(&mock, 1).await;

    h.grounds(hand).await;
    let read = h.reads(hand).await;
    assert!(text(&read).contains("lanes.get"), "{read}");
    assert_eq!(calls_of(&mock, "seats.set_brief").len(), 1);
    has_released(&mock, 2).await;
}

/// Waits until the program has ended so many sessions.
async fn has_released(mock: &Mock, times: usize) {
    for _ in 0..200 {
        if calls_of(mock, "seats.release").len() == times {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("{:?}", calls_of(mock, "seats.release"));
}

/// The program reads the item in the session of the agent that starts a worker.
#[tokio::test(flavor = "multi_thread")]
async fn notices_beside_an_answer_the_program_kept_reach_the_agent_once() {
    let mock = server().await;
    let dir = tempfile::tempdir().unwrap();
    let mut h = Harness::start(dir.path(), &mock.url);
    h.call(MAIN, "cortex.ground", json!({"workspace": "w-home"}))
        .await;
    let good = worker_text("north-hand", &format!("w-1/{NOTED_ITEM}"));
    let begins = h.starts(MAIN, WORKER, &good).await;
    assert!(is_let_through(&begins), "{begins}");
    for times in [1, 0] {
        let read = h.reads(MAIN).await;
        assert!(text(&read).contains("lanes.get"), "{read}");
        let told = read.to_string().matches("_notices_actionable").count();
        assert_eq!(told, times, "{read}");
    }
}

/// Only `compacted` takes from an agent what it has read.
#[tokio::test(flavor = "multi_thread")]
async fn each_word_of_a_hook_does_only_its_own_work() {
    let mock = server().await;
    let dir = tempfile::tempdir().unwrap();
    let mut h = Harness::start(dir.path(), &mock.url);
    h.call(MAIN, "cortex.ground", json!({"workspace": "w-home"}))
        .await;
    let said = json!({"id": "call-1", "session": "s", "agent": "", "kind": "",
        "input": "{}", "response": "{}"});
    for (word, reads) in [
        ("name_caller", true),
        ("helper_begun", true),
        ("start_failed", true),
        ("turn_ended", true),
        ("compacted", false),
    ] {
        let done = h.ask(json!({"name": word, "arguments": said})).await;
        assert!(is_let_through(&done), "{word}: {done}");
        let read = h.reads(MAIN).await;
        assert_eq!(text(&read).contains("lanes.get"), reads, "{word}: {read}");
    }
    // The main agent is no helper that could have ended.
    let done = h
        .ask(json!({"name": "helper_ended", "arguments": said}))
        .await;
    assert!(done["isError"] == true, "{done}");
}

#[tokio::test(flavor = "multi_thread")]
async fn only_the_hook_asks_whether_an_order_goes_through() {
    let mock = server().await;
    let dir = tempfile::tempdir().unwrap();
    let mut h = Harness::start(dir.path(), &mock.url);
    let said = json!({"what": "message", "input": {"message": MESSAGE}});
    let refused = h.call(MAIN, "check_order", said).await;
    assert!(text(&refused).contains("there is no tool"), "{refused}");
    // A hook that does not say what it asks about gets no yes.
    let refused = h.order(MAIN, "", json!({})).await;
    assert!(is_refused(&refused), "{refused}");
}

#[tokio::test(flavor = "multi_thread")]
async fn the_options_go_together() {
    let dir = tempfile::tempdir().unwrap();
    let check = |options: Vec<&str>| {
        let options: Vec<&str> = ["--check"].into_iter().chain(options).collect();
        program(dir.path(), "http://127.0.0.1:9", &options).output()
    };
    assert!(check(OPTIONS.to_vec()).await.unwrap().status.success());
    for left_out in ["--message", "--seats", "--item", "--brief"] {
        let at = OPTIONS.iter().position(|o| *o == left_out).unwrap();
        let mut options = OPTIONS.to_vec();
        options.drain(at..at + 2);
        assert!(
            !check(options).await.unwrap().status.success(),
            "{left_out}"
        );
    }
    // Without a blank for the seat nobody knows where the helper works.
    let mut options = OPTIONS.to_vec();
    options.extend(["--start", "kit:other=Begin."]);
    assert!(!check(options).await.unwrap().status.success());
    // An answer that is neither yes nor no is not taken for one of them.
    for option in ["--work-from-items", "--write-to-starter"] {
        for (answer, is_good) in [("true", true), ("false", true), ("", true), ("yes", false)] {
            let mut options = OPTIONS.to_vec();
            options.extend([option, answer]);
            let done = check(options).await.unwrap();
            assert_eq!(done.status.success(), is_good, "{option} `{answer}`");
        }
    }
}
