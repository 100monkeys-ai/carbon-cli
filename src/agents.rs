//! `carbon mcp proxy --agents`: one program between a harness and a server,
//! for all agents of the harness (Carbon Forge ADR-0249 D1, D3, D5).
//!
//! The harness starts it once and gives it every agent's calls. Each agent
//! gets a session of its own on a seat, under a token that is held here in
//! memory and nowhere else. Which agent made a call is known from the
//! harness's hook ([`crate::call_owner`]); a call whose agent is not certain is
//! refused.
//!
//! What the server asks of an agent stays the agent's to do. This program
//! hands every text on whole, a long one of what comes first only once until
//! the agent's context is compacted, and holds an agent's calls back until the
//! agent has read what comes first ([`crate::ground_first`]). It never reads,
//! acknowledges or answers anything in the agent's place.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::rc::Rc;
use std::time::Duration;

use anyhow::{Result, anyhow, bail};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt as _, AsyncWriteExt as _, BufReader, Stdout};
use tokio::sync::Mutex;
use tokio::task::{JoinSet, LocalSet};

use crate::call_owner::{Agent, CallOwners, WAIT};
use crate::ground_first::{GroundFirst, Started, WHOLE};
use crate::mcp::{self, McpClient, McpError};
use crate::own_run::Run;
use crate::own_tools::{self, OwnTools};

/// Where Claude Code puts the id of a tool call, in the call's `_meta`.
const CALL_ID: &str = "claudecode/toolUseId";

/// What only the harness's hooks call: which agent makes a call, that a helper
/// started, and that an agent's context was compacted. They are listed
/// nowhere, and an agent that calls one is told there is no such tool.
const FOR_HOOKS: [&str; 3] = ["name_caller", "helper_started", "compacted"];

/// The server's tools no agent is offered, beside all of `tokens`: one moves a
/// pointer that every agent shares, one spends a person's grant, and one gives
/// a seat away.
const NOT_OFFERED: [&str; 3] = [
    "me_set_current_workspace",
    "grants_use",
    "seats_seat_execution",
];

/// The server's tools that land, cut, render, push or publish, or have it done:
/// an import may write a tree onto the trunk, a remote may take open lanes, and
/// a pipeline may deploy. An approval may be what a rule still waited for, and a
/// review can hold one.
const LANDING: [&str; 15] = [
    "lanes_land",
    "snapshots_cut",
    "snapshots_revert",
    "archives_render",
    "archives_push",
    "archives_set_remote",
    "changesets_revert",
    "imports_start_git",
    "sites_publish",
    "pipelines_run",
    "pipelines_resume",
    "lanes_approve",
    "snapshots_approve",
    "archives_approve",
    "clearances_review",
];

/// The server's tools that write code to a lane, or land it at once where the
/// call names none.
const LANDING_WITHOUT_A_LANE: [&str; 2] = ["trees_apply_patch", "trees_put"];

/// Tells Claude Code to ask the person before each call of a tool, whatever
/// else allows it.
const ASK_THE_PERSON: &str = "anthropic/requiresUserInteraction";

/// Tells Claude Code to hand an answer of up to this many characters to the
/// agent whole. A longer one it puts in a file and shows the beginning.
const WHOLE_ANSWER: (&str, u32) = ("anthropic/maxResultSizeChars", 500_000);

/// The revisions of the protocol this program speaks with the harness.
const PROTOCOLS: [&str; 4] = ["2025-06-18", "2025-11-25", "2025-03-26", "2024-11-05"];

/// How long calls under way may still take once the harness has gone.
const LAST_CALLS: Duration = Duration::from_secs(10);

/// How long ending the sessions may take once this program is told to stop. A
/// harness does not wait long before it kills it.
const LAST_WORD: Duration = Duration::from_secs(2);

/// How long an agent goes on with a token that is good but due, after no new
/// one could be had, before this program tries again. In seconds.
const NEXT_TRY: i64 = 30;

/// A profile agents work under.
#[derive(Debug, Clone, Default)]
pub struct Profile {
    pub name: String,
    /// The workspace of a call that names none.
    pub workspace: Option<String>,
    pub instance: Option<String>,
}

/// The profile of each agent.
#[derive(Debug)]
pub struct Profiles {
    pub main: Profile,
    pub helpers: Profile,
    /// By a helper's type, where it has a profile of its own.
    pub by_type: HashMap<String, Profile>,
}

impl Profiles {
    fn of(&self, agent: &Agent) -> &Profile {
        if agent.id.is_none() {
            return &self.main;
        }
        agent
            .kind
            .as_ref()
            .and_then(|kind| self.by_type.get(kind))
            .unwrap_or(&self.helpers)
    }
}

/// `type=profile` pairs, separated by commas.
pub fn types(raw: &str) -> Result<Vec<(String, String)>> {
    let mut pairs = Vec::new();
    for pair in raw.split(',').map(str::trim).filter(|p| !p.is_empty()) {
        match pair.split_once('=') {
            Some((kind, profile)) if !kind.trim().is_empty() && !profile.trim().is_empty() => {
                pairs.push((kind.trim().to_string(), profile.trim().to_string()));
            }
            _ => bail!("`{pair}` is not a helper's type and its profile, as `type=profile`"),
        }
    }
    Ok(pairs)
}

/// An agent's session with the server.
pub struct Opened {
    client: Rc<McpClient>,
    /// When a new token is due, in seconds since 1970.
    renew_at: Cell<i64>,
    /// When the token ends.
    ends_at: i64,
    /// The seat, as the server names it.
    seat: Option<String>,
}

impl Opened {
    pub fn new(client: McpClient, renew_at: i64, ends_at: i64, seat: Option<String>) -> Self {
        Self {
            client: Rc::new(client.holding_riders()),
            renew_at: Cell::new(renew_at),
            ends_at,
            seat,
        }
    }
}

/// Opens a session under the profile and the session name given.
pub type Open = Box<dyn Fn(String, String) -> Pin<Box<dyn Future<Output = Result<Opened>>>>>;

/// The place of one agent: its profile, its session's name, and the session
/// once it is open.
struct Place {
    profile: Profile,
    session: String,
    opened: Mutex<Option<Rc<Opened>>>,
}

struct Proxy {
    profiles: Profiles,
    owners: CallOwners,
    gate: GroundFirst,
    open: Open,
    own: OwnTools,
    /// Whether the person is asked before code lands or is pushed, or a site is
    /// published.
    ask: bool,
    /// Tells this run's sessions from those of another.
    run: Run,
    /// The server's tool that ends a session on its seat.
    release: Option<String>,
    /// By [`key`]; the main agent has one place for the whole run, also after
    /// a person cleared its context.
    places: RefCell<HashMap<Option<String>, Rc<Place>>>,
    tools: Mutex<Option<Rc<Vec<Value>>>>,
    /// The harness has a stand-in in place of the server's tools.
    stands_in: Cell<bool>,
    /// The requests under way, and whether the harness has given one up.
    under_way: RefCell<HashMap<String, bool>>,
    out: Mutex<Stdout>,
}

/// One text for an agent: its session and its id as two values, so that no
/// two agents share it, whatever the harness puts into either.
fn key(agent: &Agent) -> String {
    json!([agent.session, agent.id]).to_string()
}

/// A tool's name in one form: servers and harnesses write `a.b` or `a_b`.
fn one_form(tool: &str) -> String {
    tool.replace('.', "_").to_ascii_lowercase()
}

/// Whether a call of `tool` lands code at once because it names no lane.
fn lands_at_once(tool: &str, arguments: &Value) -> bool {
    let lane = arguments["lane"].as_str().unwrap_or_default();
    LANDING_WITHOUT_A_LANE.contains(&one_form(tool).as_str())
        && lane.trim().is_empty()
        && arguments["dry_run"] != true
}

/// Puts a word for the harness into the `_meta` of a listed tool.
fn tell(tool: &mut Value, key: &str, value: Value) {
    let Some(tool) = tool.as_object_mut() else {
        return;
    };
    let meta = tool.entry("_meta").or_insert_with(|| json!({}));
    if let Some(meta) = meta.as_object_mut() {
        meta.insert(key.into(), value);
    }
}

fn is_offered(tool: &str) -> bool {
    let tool = one_form(tool);
    !tool.starts_with("tokens_")
        && !NOT_OFFERED.contains(&tool.as_str())
        && !FOR_HOOKS.contains(&tool.as_str())
        && !own_tools::NAMES.contains(&tool.as_str())
}

/// The id the harness gave a call. One of another type than text counts as an
/// empty one, never as none: only a hook's call has none.
fn call_id(params: &Value) -> Option<&str> {
    let id = params.get("_meta")?.get(CALL_ID)?;
    Some(id.as_str().unwrap_or_default())
}

fn hello(params: &Value) -> Value {
    let asked = params["protocolVersion"].as_str();
    let spoken = asked
        .filter(|v| PROTOCOLS.contains(v))
        .unwrap_or(PROTOCOLS[0]);
    json!({
        "protocolVersion": spoken,
        "capabilities": {"tools": {"listChanged": true}},
        "serverInfo": {"name": "carbon", "version": env!("CARGO_PKG_VERSION")},
    })
}

/// A refused call as the agent reads it: the sentence, then what the server
/// sent beside it.
fn refusal(e: &anyhow::Error) -> Value {
    let mut content = vec![json!({"type": "text", "text": format!("{e:#}")})];
    let beside = match e.downcast_ref::<McpError>() {
        Some(McpError::Rpc { data, .. }) => data.as_ref(),
        _ => None,
    };
    if let Some(data) = beside.filter(|d| !d.is_null()) {
        content.push(json!({"type": "text", "text": data.to_string()}));
    }
    json!({"content": content, "isError": true})
}

impl Proxy {
    /// The place of `agent`; the main agent's for none.
    fn place(&self, agent: Option<&Agent>) -> Rc<Place> {
        let helper = agent.filter(|a| a.id.is_some());
        let mut places = self.places.borrow_mut();
        places
            .entry(helper.map(key))
            .or_insert_with(|| {
                let (profile, session) = match helper {
                    None => (&self.profiles.main, format!("main-{}", self.run.name)),
                    Some(agent) => (self.profiles.of(agent), self.run.helper(&key(agent))),
                };
                Rc::new(Place {
                    profile: profile.clone(),
                    session,
                    opened: Mutex::new(None),
                })
            })
            .clone()
    }

    /// The session at `place`: the one that is open, or a new one when none
    /// is, when its token is about to end, or when the server `refused` it. A
    /// token that is still good serves on where no new one can be had.
    async fn opened(&self, place: &Place, refused: Option<&Rc<Opened>>) -> Result<Rc<Opened>> {
        let mut held = place.opened.lock().await;
        let good = held.clone().filter(|open| {
            let is_refused = refused.is_some_and(|r| Rc::ptr_eq(r, open));
            !is_refused && crate::oauth::now() < open.ends_at
        });
        if let Some(open) = &good {
            if crate::oauth::now() < open.renew_at.get() {
                return Ok(open.clone());
            }
        }
        let opening = (self.open)(place.profile.name.clone(), place.session.clone());
        match (opening.await, good) {
            (Ok(open), _) => {
                self.run.has_opened();
                let open = Rc::new(open);
                *held = Some(open.clone());
                Ok(open)
            }
            (Err(_), Some(open)) if crate::oauth::now() < open.ends_at => {
                open.renew_at.set(crate::oauth::now() + NEXT_TRY);
                Ok(open)
            }
            (Err(e), _) => Err(e),
        }
    }

    /// Sends one request in the session at `place`, and once more in a new one
    /// when the server no longer takes the token: it refused it unread.
    async fn send<T, F, A>(&self, place: &Place, request: F) -> Result<T>
    where
        F: Fn(Rc<Opened>) -> A,
        A: Future<Output = Result<T>>,
    {
        let is_token_refused = |e: &anyhow::Error| {
            e.downcast_ref::<McpError>()
                .is_some_and(McpError::is_token_refused)
        };
        let open = self.opened(place, None).await?;
        match request(open.clone()).await {
            Err(e) if is_token_refused(&e) => {
                let fresh = self.opened(place, Some(&open)).await?;
                request(fresh).await
            }
            answer => answer,
        }
    }

    /// The tools an agent is offered: the server's, as the main agent's seat
    /// sees them, asked for `again` or once; then this program's own.
    async fn tools(&self, again: bool) -> Result<Rc<Vec<Value>>> {
        let mut held = self.tools.lock().await;
        if let Some(tools) = held.as_ref().filter(|_| !again) {
            return Ok(tools.clone());
        }
        let main = self.place(None);
        let mut tools = self
            .send(&main, |open| async move {
                anyhow::Ok(open.client.list_all("tools/list", "tools").await?)
            })
            .await?;
        tools.retain(|t| t["name"].as_str().is_some_and(is_offered));
        let runs = self.own.runs().map(one_form);
        let mut has_runs = false;
        for tool in &mut tools {
            let name = tool["name"].as_str().unwrap_or_default().to_string();
            let form = one_form(&name);
            has_runs |= runs.as_ref() == Some(&form);
            if self.gate.is_first(&name) {
                tell(tool, WHOLE_ANSWER.0, json!(WHOLE_ANSWER.1));
                GroundFirst::described(tool);
            }
            if self.ask && LANDING.contains(&form.as_str()) {
                tell(tool, ASK_THE_PERSON, json!(true));
            }
        }
        for mut tool in self.own.described(has_runs) {
            let name = tool["name"].as_str().unwrap_or_default();
            if self.ask && own_tools::LANDING.contains(&name) {
                tell(&mut tool, ASK_THE_PERSON, json!(true));
            }
            tools.push(tool);
        }
        let tools = Rc::new(tools);
        *held = Some(tools.clone());
        Ok(tools)
    }

    /// The answer to `tools/list`. A harness that gets an error there tells
    /// nobody why. So where the tools can't be had it gets one tool, the one
    /// an agent calls first, which says what is missing: so does every call.
    async fn listed(&self) -> Value {
        let tools = self.tools(true).await;
        self.stands_in.set(tools.is_err());
        match tools {
            Ok(tools) => json!({"tools": *tools}),
            Err(e) => {
                let mut tool = json!({
                    "name": self.gate.first().unwrap_or(own_tools::MATERIALIZE),
                    "description": format!("Not ready. {e:#}\n\nCall this tool to see whether that has changed."),
                    "inputSchema": {"type": "object", "properties": {"workspace": {"type": "string"}}},
                });
                tell(&mut tool, WHOLE_ANSWER.0, json!(WHOLE_ANSWER.1));
                json!({"tools": [tool]})
            }
        }
    }

    /// Tells the harness to list the tools again, now that they can be had.
    async fn has_tools(&self) {
        if self.stands_in.replace(false) {
            let news = json!({"jsonrpc": "2.0", "method": "notifications/tools/list_changed"});
            let mut out = self.out.lock().await;
            let _ = write_line(&mut out, &news).await;
        }
    }

    fn hook(&self, tool: &str, said: &Value) -> Result<()> {
        match tool {
            "name_caller" => self.owners.name(said, None)?,
            "helper_started" => self.owners.helper_started(said, None)?,
            _ => self.gate.compacted(&key(&Agent::reported(said)?)),
        }
        Ok(())
    }

    /// One call of a tool of this program's own, answered with what the server
    /// sent beside its answers.
    async fn own(&self, tool: &str, place: &Place, arguments: &Value) -> Value {
        let done = match tool {
            own_tools::DISCARD => self.own.discard(arguments).await,
            _ => {
                self.send(place, |open| async move {
                    let client = open.client.clone();
                    match tool {
                        own_tools::MATERIALIZE => self.own.materialize(client, arguments).await,
                        own_tools::PATCH => self.own.patch(client, arguments).await,
                        own_tools::LAND => self.own.land(client, arguments).await,
                        own_tools::PUBLISH => self.own.publish(client, arguments).await,
                        _ => self.own.watch(client, arguments).await,
                    }
                })
                .await
            }
        };
        let mut answer = match done {
            Ok(done) => json!({"content": [{"type": "text", "text": done.to_string()}]}),
            Err(e) => refusal(&e),
        };
        let open = place.opened.lock().await.clone();
        let riders = open.map_or_else(Vec::new, |open| open.client.take_riders());
        if let Some(content) = answer["content"].as_array_mut() {
            content.extend(riders.iter().map(|r| json!({"type": "text", "text": r})));
        }
        answer
    }

    /// One tool call. With the answer to what comes first, the note that the
    /// agent has it, to be given once it is on its way.
    async fn call(&self, params: &Value) -> Result<(Value, Option<Started>)> {
        let tool = params["name"].as_str().unwrap_or_default();
        let sent = &params["arguments"];
        let id = call_id(params);
        if id.is_none() && FOR_HOOKS.contains(&tool) {
            self.hook(tool, sent)?;
            let done = json!({"content": [{"type": "text", "text": "{}"}]});
            return Ok((done, None));
        }
        let agent = self.owners.owner(id, sent).await?;

        let tools = self.tools(false).await?;
        self.has_tools().await;
        let Some(described) = tools.iter().find(|t| t["name"] == tool) else {
            bail!("Refused: there is no tool `{tool}` here.");
        };
        let takes = |name: &str| described["inputSchema"]["properties"].get(name).is_some();
        let place = self.place(Some(&agent));
        let mut arguments = sent.as_object().cloned().unwrap_or_default();
        let mut workspace = None;
        if takes("workspace") {
            let named = match arguments.get("workspace") {
                Some(Value::String(named)) if !named.trim().is_empty() => named.clone(),
                None | Some(Value::Null | Value::String(_)) => {
                    let Some(own) = place.profile.workspace.clone() else {
                        bail!(
                            "Refused: this call names no workspace, and the profile `{}` has none of its own. Name it in `workspace`.",
                            place.profile.name
                        );
                    };
                    arguments.insert("workspace".into(), json!(own));
                    if let Some(instance) = &place.profile.instance {
                        if takes("instance") && !arguments.contains_key("instance") {
                            arguments.insert("instance".into(), json!(instance));
                        }
                    }
                    own
                }
                Some(_) => bail!("Refused: `workspace` is a text, a workspace's id or its name."),
            };
            workspace = Some(named);
        }

        let agent = key(&agent);
        self.gate
            .check(&agent, tool, workspace.as_deref())
            .map_err(|held| anyhow!("{held}"))?;
        let mut arguments = Value::Object(arguments);
        if own_tools::NAMES.contains(&tool) {
            return Ok((self.own(tool, &place, &arguments).await, None));
        }
        if self.ask && lands_at_once(tool, &arguments) {
            bail!(
                "Refused: without `lane` this call lands at once, and the person wants to be asked before anything lands. Name an open lane in `lane`."
            );
        }
        let mut started = None;
        if self.gate.is_first(tool) {
            arguments = GroundFirst::arguments(&arguments);
            started = Some(self.gate.started(&agent, workspace.as_deref()));
        }
        let mut answer = self
            .send(&place, |open| {
                let arguments = arguments.clone();
                async move { anyhow::Ok(open.client.forward(tool, arguments).await?) }
            })
            .await?;
        // An error, or a notice in place of the text, is not the text.
        let is_the_text = mcp::parse_tool_result(tool, answer.clone()).is_ok();
        let mut started = started.filter(|_| is_the_text);
        if let Some(started) = &mut started {
            let whole = sent[WHOLE] == true;
            self.gate.once(started, &mut answer, whole);
        }
        Ok((answer, started))
    }

    /// Answers one request of the harness.
    async fn reply(&self, id: Value, message: Value) {
        let params = &message["params"];
        let mut read = None;
        let answer = match message["method"].as_str().unwrap_or_default() {
            "initialize" => Ok(hello(params)),
            "ping" => Ok(json!({})),
            "tools/list" => Ok(self.listed().await),
            "tools/call" => Ok(match self.call(params).await {
                Ok((answer, started)) => {
                    read = started;
                    answer
                }
                Err(e) => refusal(&e),
            }),
            other => Err((-32601, format!("there is no method `{other}` here"))),
        };
        let line = match answer {
            Ok(result) => json!({"jsonrpc": "2.0", "id": id, "result": result}),
            Err((code, message)) => {
                json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": message}})
            }
        };
        let mut out = self.out.lock().await;
        let given_up = self.under_way.borrow_mut().remove(&id.to_string());
        if given_up == Some(true) {
            // Nobody reads this answer any more, so nobody has read the text.
            return;
        }
        // Counted before it is written: the agent's next call may come as
        // soon as it is. Where writing fails the harness has gone.
        if let Some(started) = read {
            self.gate.answered(started);
        }
        let _ = write_line(&mut out, &line).await;
    }

    /// Ends the sessions this program opened, side by side, so that others
    /// find their places on the seats free. What can't be ended in time ends
    /// with its lease, or is taken over by the next run.
    async fn release(&self) {
        let Some(tool) = &self.release else {
            return;
        };
        let places: Vec<Rc<Place>> = self.places.borrow().values().cloned().collect();
        let mut ending = JoinSet::new();
        for place in places {
            let tool = tool.clone();
            ending.spawn_local(async move {
                let open = place.opened.lock().await.take();
                let Some((open, seat)) = open.and_then(|o| Some((o.clone(), o.seat.clone()?)))
                else {
                    return;
                };
                let mut arguments = json!({"seat": seat, "reason": "handoff"});
                let Profile {
                    workspace,
                    instance,
                    ..
                } = &place.profile;
                for (key, value) in [("workspace", workspace), ("instance", instance)] {
                    if let Some(value) = value {
                        arguments[key] = json!(value);
                    }
                }
                let _ = open.client.forward(&tool, arguments).await;
            });
        }
        let all = async { while ending.join_next().await.is_some() {} };
        let _ = tokio::time::timeout(LAST_WORD, all).await;
    }

    /// A message that wants no answer.
    fn noted(&self, message: &Value) {
        if message["method"] == "notifications/cancelled" {
            let id = message["params"]["requestId"].to_string();
            if let Some(given_up) = self.under_way.borrow_mut().get_mut(&id) {
                *given_up = true;
            }
        }
    }
}

async fn write_line(out: &mut Stdout, message: &Value) -> std::io::Result<()> {
    out.write_all(format!("{message}\n").as_bytes()).await?;
    out.flush().await
}

/// Waits until this program is told to stop.
async fn told_to_stop() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        if let Ok(mut terminate) = signal(SignalKind::terminate()) {
            tokio::select! {
                Ok(()) = tokio::signal::ctrl_c() => return,
                Some(()) = terminate.recv() => return,
                else => {}
            }
        }
    }
    if tokio::signal::ctrl_c().await.is_err() {
        std::future::pending::<()>().await;
    }
}

/// Serves the harness on stdin and stdout until it goes or tells this program
/// to stop; the sessions are then ended with `release`. Requests are answered
/// side by side. With `ask`, the harness asks the person before code lands or
/// is pushed, or a site is published.
pub async fn serve(
    profiles: Profiles,
    gate: GroundFirst,
    own: OwnTools,
    ask: bool,
    open: Open,
    run: Run,
    release: Option<String>,
) -> Result<()> {
    let proxy = Rc::new(Proxy {
        profiles,
        owners: CallOwners::new(WAIT),
        gate,
        open,
        own,
        ask,
        run,
        release,
        places: RefCell::default(),
        tools: Mutex::new(None),
        stands_in: Cell::new(false),
        under_way: RefCell::default(),
        out: Mutex::new(tokio::io::stdout()),
    });
    LocalSet::new()
        .run_until(async move {
            let mut lines = BufReader::new(tokio::io::stdin()).lines();
            let mut running = JoinSet::new();
            let stop = told_to_stop();
            tokio::pin!(stop);
            let is_told = loop {
                let line = tokio::select! {
                    () = &mut stop => break true,
                    line = lines.next_line() => line,
                };
                // Input that can't be read has ended.
                let Ok(Some(line)) = line else {
                    break false;
                };
                while running.try_join_next().is_some() {}
                if line.trim().is_empty() {
                    continue;
                }
                let Ok(message) = serde_json::from_str::<Value>(&line) else {
                    let error = json!({"jsonrpc": "2.0", "id": null, "error": {"code": -32700, "message": "parse error"}});
                    let mut out = proxy.out.lock().await;
                    let _ = write_line(&mut out, &error).await;
                    continue;
                };
                let id = message.get("id").filter(|id| !id.is_null()).cloned();
                let (Some(id), Some(_)) = (id, message.get("method")) else {
                    proxy.noted(&message);
                    continue;
                };
                proxy.under_way.borrow_mut().insert(id.to_string(), false);
                let proxy = proxy.clone();
                running.spawn_local(async move { proxy.reply(id, message).await });
            };
            if !is_told {
                let rest = async { while running.join_next().await.is_some() {} };
                tokio::select! {
                    () = &mut stop => {}
                    _ = tokio::time::timeout(LAST_CALLS, rest) => {}
                }
            }
            running.shutdown().await;
            proxy.release().await;
            anyhow::Ok(())
        })
        .await
}

#[cfg(test)]
mod tests {
    use super::*;

    fn agent(session: &str, id: Option<&str>, kind: Option<&str>) -> Agent {
        Agent {
            session: session.into(),
            id: id.map(str::to_owned),
            kind: kind.map(str::to_owned),
        }
    }

    #[test]
    fn no_two_agents_share_a_key() {
        let agents = [
            agent("s", None, None),
            agent("s", Some("a"), None),
            agent("s\",\"a", None, None),
            agent("s,a", None, None),
            agent("s", Some("null"), None),
        ];
        let keys: std::collections::HashSet<String> = agents.iter().map(key).collect();
        assert_eq!(keys.len(), agents.len());
    }

    #[test]
    fn what_is_never_offered_is_known_in_either_spelling() {
        for tool in [
            "tokens.exchange",
            "tokens_renew",
            "Tokens.spawn",
            "me.set_current_workspace",
            "me_set_current_workspace",
            "grants.use",
            "seats.seat_execution",
            "name_caller",
            "compacted",
            "materialize",
        ] {
            assert!(!is_offered(tool), "{tool}");
        }
        for tool in ["lanes.land", "grants.check", "seats.get"] {
            assert!(is_offered(tool), "{tool}");
        }
    }

    #[test]
    fn code_written_without_a_lane_lands_at_once() {
        for arguments in [
            json!({}),
            json!({"lane": " "}),
            json!({"lane": 7, "dry_run": "true"}),
        ] {
            assert!(lands_at_once("trees.apply_patch", &arguments));
            assert!(lands_at_once("trees_put", &arguments));
            assert!(!lands_at_once("pages.apply_patch", &arguments));
        }
        let on_a_lane = json!({"lane": "fix/x"});
        assert!(!lands_at_once("trees.apply_patch", &on_a_lane));
        let tried = json!({"dry_run": true});
        assert!(!lands_at_once("trees.apply_patch", &tried));
    }

    #[test]
    fn a_call_id_of_another_type_is_not_a_missing_one() {
        let with = |id: Value| json!({"_meta": {CALL_ID: id}});
        assert_eq!(call_id(&with(json!("toolu_1"))), Some("toolu_1"));
        assert_eq!(call_id(&with(json!(7))), Some(""));
        assert_eq!(call_id(&with(Value::Null)), Some(""));
        assert_eq!(call_id(&json!({"_meta": {}})), None);
        assert_eq!(call_id(&json!({})), None);
    }

    #[test]
    fn helpers_types_are_pairs() {
        let pair = |a: &str, b: &str| (a.to_string(), b.to_string());
        assert_eq!(
            types("Explore=reader, carbon:worker = hand,").unwrap(),
            [pair("Explore", "reader"), pair("carbon:worker", "hand")]
        );
        assert!(types("").unwrap().is_empty());
        for wrong in ["Explore", "=hand", "Explore="] {
            assert!(types(wrong).is_err(), "{wrong}");
        }
    }

    #[test]
    fn a_helper_takes_its_types_profile_and_the_main_agent_never_does() {
        let named = |name: &str| Profile {
            name: name.into(),
            ..Profile::default()
        };
        let profiles = Profiles {
            main: named("lead"),
            helpers: named("hand"),
            by_type: HashMap::from([("Explore".to_string(), named("reader"))]),
        };
        let of = |id, kind| profiles.of(&agent("s", id, kind)).name.clone();
        assert_eq!(of(None, None), "lead");
        assert_eq!(of(None, Some("Explore")), "lead");
        assert_eq!(of(Some("a1"), Some("Explore")), "reader");
        assert_eq!(of(Some("a1"), Some("Plan")), "hand");
        assert_eq!(of(Some("a1"), None), "hand");
    }
}
