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
//! hands every text on whole, and holds an agent's calls back until the agent
//! has read what comes first ([`crate::ground_first`]). It never reads,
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
use crate::ground_first::{GroundFirst, Started};
use crate::mcp::{self, McpClient, McpError};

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

/// Tells Claude Code to hand an answer of up to this many characters to the
/// agent whole. A longer one it puts in a file and shows the beginning.
const WHOLE_ANSWER: (&str, u32) = ("anthropic/maxResultSizeChars", 500_000);

/// The revisions of the protocol this program speaks with the harness.
const PROTOCOLS: [&str; 4] = ["2025-06-18", "2025-11-25", "2025-03-26", "2024-11-05"];

/// How long calls under way may still take once the harness has gone.
const LAST_CALLS: Duration = Duration::from_secs(10);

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
    pub client: McpClient,
    /// When a new token is due, in seconds since 1970.
    pub renew_at: i64,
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
    /// Tells this run's sessions from those of another.
    run: String,
    helpers: Cell<usize>,
    /// By [`key`]; the main agent has one place for the whole run, also after
    /// a person cleared its context.
    places: RefCell<HashMap<Option<String>, Rc<Place>>>,
    tools: Mutex<Option<Rc<Vec<Value>>>>,
    /// The requests under way, and whether the harness has given one up.
    under_way: RefCell<HashMap<String, bool>>,
    out: Mutex<Stdout>,
}

/// One text for an agent: its session and its id as two values, so that no
/// two agents share it, whatever the harness puts into either.
fn key(agent: &Agent) -> String {
    json!([agent.session, agent.id]).to_string()
}

fn is_offered(tool: &str) -> bool {
    let tool = tool.replace('.', "_").to_ascii_lowercase();
    !tool.starts_with("tokens_")
        && !NOT_OFFERED.contains(&tool.as_str())
        && !FOR_HOOKS.contains(&tool.as_str())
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
        "capabilities": {"tools": {}},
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
                    None => (&self.profiles.main, format!("main-{}", self.run)),
                    Some(agent) => {
                        let n = self.helpers.get() + 1;
                        self.helpers.set(n);
                        let session = format!("helper-{}-{n}", self.run);
                        (self.profiles.of(agent), session)
                    }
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
    /// is, when its token is about to end, or when the server `refused` it.
    async fn opened(&self, place: &Place, refused: Option<&Rc<Opened>>) -> Result<Rc<Opened>> {
        let mut held = place.opened.lock().await;
        if let Some(open) = held.as_ref() {
            let is_refused = refused.is_some_and(|r| Rc::ptr_eq(r, open));
            if !is_refused && crate::oauth::now() < open.renew_at {
                return Ok(open.clone());
            }
        }
        let opening = (self.open)(place.profile.name.clone(), place.session.clone());
        let open = Rc::new(opening.await?);
        *held = Some(open.clone());
        Ok(open)
    }

    /// Sends one request in the session at `place`, and once more in a new one
    /// when the server no longer takes the token. It refused it unread.
    async fn send<T, F, A>(&self, place: &Place, request: F) -> Result<T>
    where
        F: Fn(Rc<Opened>) -> A,
        A: Future<Output = Result<T, McpError>>,
    {
        let open = self.opened(place, None).await?;
        match request(open.clone()).await {
            Err(e) if e.is_auth() => {
                let fresh = self.opened(place, Some(&open)).await?;
                Ok(request(fresh).await?)
            }
            answer => Ok(answer?),
        }
    }

    /// The server's tools an agent is offered, as the main agent's seat sees
    /// them; asked for `again`, or once.
    async fn tools(&self, again: bool) -> Result<Rc<Vec<Value>>> {
        let mut held = self.tools.lock().await;
        if let Some(tools) = held.as_ref().filter(|_| !again) {
            return Ok(tools.clone());
        }
        let main = self.place(None);
        let mut tools = self
            .send(&main, |open| async move {
                open.client.list_all("tools/list", "tools").await
            })
            .await?;
        tools.retain(|t| t["name"].as_str().is_some_and(is_offered));
        let is_first = |t: &Value| t["name"].as_str().is_some_and(|n| self.gate.is_first(n));
        for tool in tools.iter_mut().filter(|t| is_first(t)) {
            let Some(tool) = tool.as_object_mut() else {
                continue;
            };
            let meta = tool.entry("_meta").or_insert_with(|| json!({}));
            if let Some(meta) = meta.as_object_mut() {
                meta.insert(WHOLE_ANSWER.0.into(), json!(WHOLE_ANSWER.1));
            }
        }
        let tools = Rc::new(tools);
        *held = Some(tools.clone());
        Ok(tools)
    }

    fn hook(&self, tool: &str, said: &Value) -> Result<()> {
        match tool {
            "name_caller" => self.owners.name(said, None)?,
            "helper_started" => self.owners.helper_started(said, None)?,
            _ => self.gate.compacted(&key(&Agent::reported(said)?)),
        }
        Ok(())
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
        let mut started = None;
        if self.gate.is_first(tool) {
            arguments = GroundFirst::arguments(&arguments);
            started = Some(self.gate.started(&agent, workspace.as_deref()));
        }
        let answer = self
            .send(&place, |open| {
                let arguments = arguments.clone();
                async move { open.client.forward(tool, arguments).await }
            })
            .await?;
        // An error, or a notice in place of the text, is not the text.
        let is_the_text = mcp::parse_tool_result(tool, answer.clone()).is_ok();
        Ok((answer, started.filter(|_| is_the_text)))
    }

    /// Answers one request of the harness.
    async fn reply(&self, id: Value, message: Value) {
        let params = &message["params"];
        let mut read = None;
        let answer = match message["method"].as_str().unwrap_or_default() {
            "initialize" => Ok(hello(params)),
            "ping" => Ok(json!({})),
            "tools/list" => match self.tools(true).await {
                Ok(tools) => Ok(json!({"tools": *tools})),
                Err(e) => Err((-32000, format!("{e:#}"))),
            },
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

/// Serves the harness on stdin and stdout until it goes. Requests are answered
/// side by side.
pub async fn serve(profiles: Profiles, gate: GroundFirst, open: Open) -> Result<()> {
    let mut run = [0u8; 4];
    getrandom::getrandom(&mut run).map_err(|e| anyhow!("no random name for this run: {e}"))?;
    let proxy = Rc::new(Proxy {
        profiles,
        owners: CallOwners::new(WAIT),
        gate,
        open,
        run: hex::encode(run),
        helpers: Cell::new(0),
        places: RefCell::default(),
        tools: Mutex::new(None),
        under_way: RefCell::default(),
        out: Mutex::new(tokio::io::stdout()),
    });
    LocalSet::new()
        .run_until(async move {
            let mut lines = BufReader::new(tokio::io::stdin()).lines();
            let mut running = JoinSet::new();
            while let Some(line) = lines.next_line().await? {
                while running.try_join_next().is_some() {}
                if line.trim().is_empty() {
                    continue;
                }
                let Ok(message) = serde_json::from_str::<Value>(&line) else {
                    let error = json!({"jsonrpc": "2.0", "id": null, "error": {"code": -32700, "message": "parse error"}});
                    let mut out = proxy.out.lock().await;
                    write_line(&mut out, &error).await?;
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
            }
            let rest = async { while running.join_next().await.is_some() {} };
            let _ = tokio::time::timeout(LAST_CALLS, rest).await;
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
        ] {
            assert!(!is_offered(tool), "{tool}");
        }
        for tool in ["lanes.land", "grants.check", "seats.get"] {
            assert!(is_offered(tool), "{tool}");
        }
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
