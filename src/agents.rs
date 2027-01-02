//! `carbon mcp proxy --agents`: one program between a harness and a server,
//! for all agents of the harness (Carbon Forge ADR-0249 D1, D3, D5).
//!
//! The harness starts it once and gives it every agent's calls. Each agent
//! gets a session of its own on a seat, under a token that is held here in
//! memory and nowhere else. Which agent made a call is known from the
//! harness's hook ([`crate::call_owner`], and for Grok [`crate::call_tickets`]);
//! a call whose agent is not certain is refused.
//!
//! What the server asks of an agent stays the agent's to do. This program
//! hands every text on whole, but for a long one of what comes first that the
//! agent was given minutes ago for another workspace and a few fixed lists it
//! has, and holds an agent's calls back until the agent has read what comes first
//! ([`crate::ground_first`]). It never reads, acknowledges or answers anything
//! in the agent's place.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::fmt;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::rc::Rc;
use std::time::{Duration, Instant};

use anyhow::{Result, anyhow, bail};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt as _, AsyncWriteExt as _, BufReader, Stdout};
use tokio::sync::Mutex;
use tokio::task::{JoinSet, LocalSet};

use crate::call_owner::{self, Agent, CallOwners, Refusal, WAIT};
use crate::call_tickets;
use crate::carried::Carried;
use crate::ground_first::{self, GroundFirst, Started, WHOLE};
use crate::list_age::ListAge;
use crate::mcp::{self, McpClient, McpError, SeatTurn};
use crate::orders::{self, Item, Orders, Work};
use crate::own_run::Run;
use crate::own_tools::{self, OwnTools};
use crate::short_answers;
use crate::too_long;

/// Where Claude Code puts the id of a tool call, in the call's `_meta`.
const CALL_ID: &str = "claudecode/toolUseId";

/// Where Codex puts it. A hook's own call has none.
const CODEX_CALL_ID: &str = "callId";

/// Where Codex puts the thread a call comes from, in the `_meta` of an agent's
/// call and of a hook's: each agent has a thread of its own.
const CODEX_THREAD: &str = "threadId";

/// Where Codex puts the session of an agent's call: the thread of the session's
/// main agent, for a helper and for a helper's helper too.
const CODEX_SESSION: &str = "sessionId";

/// What only the harness's hooks call: which agent makes a call, that a helper
/// started or has finished, which agent started it, that a start failed or was
/// denied, that an agent's turn ended, that its context was compacted, and that
/// the harness's run has ended. They are listed nowhere, and an agent that calls
/// one is told there is no such tool.
const FOR_HOOKS: [&str; 8] = [
    "name_caller",
    "helper_started",
    "helper_ended",
    "helper_begun",
    "start_failed",
    "turn_ended",
    "compacted",
    "run_ended",
];

/// Told once to a helper that goes on after its end.
const COPIES_GONE: &str = "The copies of code you made were deleted when you finished, so make a new one if you still need it.";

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

/// The revisions of the protocol this program speaks with a harness that says
/// `initialize` first.
const PROTOCOLS: [&str; 4] = ["2025-06-18", "2025-11-25", "2025-03-26", "2024-11-05"];

/// The revision that has no `initialize`: the harness asks `server/discover`,
/// and names the revision in each request. Codex shares one program among its
/// agents only under this one.
const NEWEST: &str = "2026-07-28";

/// Where a request names its revision, in its `_meta`.
const PROTOCOL: &str = "io.modelcontextprotocol/protocolVersion";

/// Where a message of the newest revision names the request that subscribed to
/// it, in its `_meta`.
const SUBSCRIPTION: &str = "io.modelcontextprotocol/subscriptionId";

/// The error for a revision this program does not speak.
const UNSUPPORTED_PROTOCOL: i64 = -32022;

/// How long calls under way may still take once the harness has gone.
const LAST_CALLS: Duration = Duration::from_secs(10);

/// How long ending the sessions may take once this program is told to stop. A
/// harness may kill it sooner: Claude Code does after half a second. What is
/// open then, the next program takes over.
const LAST_WORD: Duration = Duration::from_secs(2);

/// How often this program looks for copies of code that nobody took over in time
/// from a program that has ended.
const NEXT_CLEARING: Duration = Duration::from_secs(10);

/// How long an agent waits for a place on a seat that is full. A harness that
/// starts its programs anew does so while the old ones are still ending.
const PATIENCE: Duration = Duration::from_secs(3);

/// How long after a refusal the seat is asked for again, and twice as long
/// after each further one.
const FIRST_PAUSE: Duration = Duration::from_millis(250);

/// The same for the tools, while the harness has a stand-in for them.
const FIRST_LOOK: Duration = Duration::from_secs(5);
const LONGEST_LOOK: Duration = Duration::from_secs(60);

/// How long a start waits for the server's word on its seat and its item. The
/// harness's hook waits 60 seconds for this program, and the agent is to read
/// why.
const START_CHECK: Duration = Duration::from_secs(50);

/// How long an agent goes on with a token that is good but due, after no new
/// one could be had, before this program tries again. In seconds.
const NEXT_TRY: i64 = 30;

tokio::task_local! {
    /// The harness's id of the request that a task answers, as `under_way` has it.
    static REQUEST: String;
}

/// The harness this program serves: what it says about a call, and where.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Harness {
    #[default]
    ClaudeCode,
    Codex,
    Grok,
}

impl Harness {
    /// The harness of that name; Claude Code for none.
    pub fn named(name: Option<&str>) -> Result<Self> {
        match name.map(str::trim) {
            None | Some("claude-code") => Ok(Self::ClaudeCode),
            Some("codex") => Ok(Self::Codex),
            Some("grok") => Ok(Self::Grok),
            Some(other) => bail!("--harness is `claude-code`, `codex` or `grok`, not `{other}`"),
        }
    }

    /// A tool as this harness is to see it. Grok leaves out one whose name has
    /// a dot.
    fn lists(self, tool: &Value) -> Value {
        let mut tool = tool.clone();
        if self == Self::Grok {
            let name = one_form(tool["name"].as_str().unwrap_or_default());
            tool["name"] = json!(name);
        }
        tool
    }

    /// Whether this harness calls `tool` by `name`.
    fn calls(self, tool: &Value, name: &str) -> bool {
        let own = tool["name"].as_str().unwrap_or_default();
        own == name || (self == Self::Grok && one_form(own) == name)
    }

    /// The id the harness gave a call. Grok gives none.
    fn call_id(self, params: &Value) -> Option<&str> {
        match self {
            Self::ClaudeCode => call_id(params),
            Self::Codex => id_under(CODEX_CALL_ID, params),
            Self::Grok => None,
        }
    }

    /// What a hook said. Claude Code fills the agent into the message. A hook
    /// of Codex cannot do that for a main agent, so there the agent is the
    /// thread Codex itself puts on the message: the main agent where that is
    /// the session. What the message says about the agent is not read.
    fn said(self, params: &Value) -> Result<Value, Refusal> {
        let mut said = params["arguments"].clone();
        if self == Self::Codex {
            let thread = text_in(&params["_meta"], CODEX_THREAD);
            let (Some(thread), Some(session)) = (thread, text_in(&said, "session")) else {
                return Err(Refusal::HookSaidTooLittle);
            };
            let helper = codex_helper(session, thread);
            // The thread alone tells an agent from every other. A helper that
            // is resumed keeps it, and may be given another session.
            let known = json!({"session": thread, "agent": helper, "kind": ""});
            let fields = said.as_object_mut().ok_or(Refusal::HookSaidTooLittle)?;
            fields.extend(known.as_object().cloned().unwrap_or_default());
        }
        Ok(said)
    }

    /// Refuses a call that the harness itself puts down to another agent than
    /// the hook named, or to none. Only Codex says it with the call.
    fn confirm(self, params: &Value, agent: &Agent) -> Result<(), Refusal> {
        if self != Self::Codex {
            return Ok(());
        }
        let of = |key: &str| text_in(&params["_meta"], key);
        let (Some(thread), Some(session)) = (of(CODEX_THREAD), of(CODEX_SESSION)) else {
            return Err(Refusal::NotConfirmed);
        };
        let named = agent.id.as_deref().unwrap_or_default();
        if agent.session == thread && named == codex_helper(session, thread) {
            Ok(())
        } else {
            Err(Refusal::NotConfirmed)
        }
    }
}

/// The text under `key`: none where it is missing, empty or not filled in.
fn text_in<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    let text = value[key].as_str()?;
    (!text.is_empty() && !text.contains("${")).then_some(text)
}

/// A helper of Codex, by its thread; empty for a main agent, whose thread has
/// the id of its session.
fn codex_helper<'a>(session: &str, thread: &'a str) -> &'a str {
    if session == thread { "" } else { thread }
}

/// How this program serves: which harness, and whether the person is asked
/// before code lands or is pushed, or a site is published.
#[derive(Debug, Clone)]
pub struct Manner {
    pub harness: Harness,
    pub ask: bool,
    /// The folder where Grok's hooks leave the tickets of calls.
    pub tickets: Option<PathBuf>,
    /// What helpers start with and are written to with, and whether they work
    /// only from items.
    pub orders: Option<Orders>,
}

/// A profile agents work under.
#[derive(Debug, Clone, Default)]
pub struct Profile {
    pub name: String,
    /// The workspace of a call that names none.
    pub workspace: Option<String>,
    pub instance: Option<String>,
    /// The seat grant its sessions are opened under.
    pub grant: Option<String>,
}

/// The profile of each agent.
#[derive(Debug)]
pub struct Profiles {
    pub main: Profile,
    pub helpers: Profile,
    /// By a helper's type, where it has a profile of its own.
    pub by_type: HashMap<String, Profile>,
    /// Every profile with a seat, for an agent that names its seat.
    pub by_name: HashMap<String, Profile>,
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
    /// The server's id of the session.
    session: Option<String>,
}

impl Opened {
    pub fn new(client: McpClient, renew_at: i64, ends_at: i64, seat: Option<String>) -> Self {
        Self {
            client: Rc::new(client.holding_riders()),
            renew_at: Cell::new(renew_at),
            ends_at,
            seat,
            session: None,
        }
    }

    /// The same, with the server's id of the session.
    pub fn in_session(self, session: Option<String>) -> Self {
        Self { session, ..self }
    }
}

/// Opens a session under the profile and the session name given.
pub type Open = Box<dyn Fn(String, String) -> Pin<Box<dyn Future<Output = Result<Opened>>>>>;

/// The server's refusal to open one more session on a seat that is full.
#[derive(Debug)]
pub struct AtCap(pub String);

impl fmt::Display for AtCap {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for AtCap {}

fn is_at_cap(e: &anyhow::Error) -> bool {
    e.downcast_ref::<AtCap>().is_some()
}

/// Whether the seat is full, or busy opening other sessions: either may have
/// changed a little later.
fn has_no_place(e: &anyhow::Error) -> bool {
    let refused = e.downcast_ref::<McpError>();
    is_at_cap(e) || refused.is_some_and(|e| e.seat_busy_for().is_some())
}

/// A call of a tool that is in the list, because the main agent's seat has it,
/// and that the seat of the agent has not.
#[derive(Debug, thiserror::Error)]
#[error("{said}")]
struct NotOnItsSeat {
    said: String,
    /// What the server sent beside its refusal.
    beside: Option<Value>,
}

/// The error `e` of a call of the listed `tool` by an agent under the profile
/// `own`, with the reason. Under the main agent's grant it stays as it is: the
/// list is that grant's, so it is the list that is out of date.
fn not_on_its_seat(main: &Profile, own: &Profile, tool: &str, e: anyhow::Error) -> anyhow::Error {
    if own.grant == main.grant {
        return e;
    }
    let beside = match e.downcast_ref::<McpError>() {
        Some(McpError::Rpc { data, .. }) => data.clone(),
        _ => None,
    };
    // The last text is the server's. Those before it say what was done until
    // then, and stay.
    let mut said: Vec<String> = e.chain().map(ToString::to_string).collect();
    said.pop();
    said.push(format!(
        "Refused: your seat does not have the tool `{tool}`. You see it because all agents here are shown one list, that of the main agent's seat (profile `{}`). You work under the profile `{}`, and its seat grant {} leaves this tool out. Only the person who made that grant can add it: say to the agent that started you which tool is missing and what for. The server did not carry out this call, and calling again does not change that.",
        main.name,
        own.name,
        own.grant.as_deref().unwrap_or_default(),
    ));
    let said = said.join(": ");
    anyhow!(NotOnItsSeat { said, beside })
}

/// The place of one agent: its profile, its session's name, and the session
/// once it is open.
struct Place {
    profile: Profile,
    /// What this run calls the agent, whichever session it has.
    name: String,
    /// The name of its session: the same, or what a dead run called it.
    session: RefCell<String>,
    opened: Mutex<Option<Rc<Opened>>>,
    /// An agent has called from here.
    is_used: Cell<bool>,
    /// It has had a session, so its seat is settled.
    had_session: Cell<bool>,
    /// How many of its calls are under way.
    calls: Cell<usize>,
    /// The harness said that the agent has finished, and it has not called since.
    has_finished: Cell<bool>,
    /// What goes beside the calls of the agent that called here last.
    carried: RefCell<Carried>,
}

impl Place {
    fn new(profile: Profile, name: String) -> Rc<Self> {
        Rc::new(Self {
            profile,
            session: RefCell::new(name.clone()),
            name,
            opened: Mutex::new(None),
            is_used: Cell::new(false),
            had_session: Cell::new(false),
            calls: Cell::new(0),
            has_finished: Cell::new(false),
            carried: RefCell::default(),
        })
    }

    /// Whether its agent has finished, and no call of it is under way: one that
    /// is would open a session again.
    fn is_done(&self) -> bool {
        self.has_finished.get() && self.calls.get() == 0
    }
}

/// A call under way at a place. Its agent is at work, also where the harness
/// had said that it has finished.
struct UnderWay(Rc<Place>);

impl UnderWay {
    fn at(place: &Rc<Place>) -> Self {
        place.is_used.set(true);
        place.has_finished.set(false);
        place.calls.set(place.calls.get() + 1);
        Self(place.clone())
    }
}

impl Drop for UnderWay {
    fn drop(&mut self) {
        self.0.calls.set(self.0.calls.get() - 1);
    }
}

/// What opens the agents' sessions.
struct Sessions {
    open: Open,
    /// Tells this run's sessions from those of another.
    run: RefCell<Run>,
    /// The server's tool that ends a session on its seat.
    release: Option<String>,
    /// This program is ending and opens none any more.
    is_ending: Cell<bool>,
}

/// The names of sessions of this program's kind in `text`, but for `own`.
fn sessions_in<'a>(text: &'a str, own: &str) -> Vec<&'a str> {
    let of_a_name = |c: char| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-';
    let mut names: Vec<&str> = text
        .split(|c: char| !of_a_name(c))
        .filter(|word| word.starts_with("main-") || word.starts_with("helper-"))
        .filter(|word| *word != own)
        .collect();
    names.dedup();
    names
}

impl Sessions {
    /// The session at `place`: the one that is open, or a new one when none
    /// is, when its token is about to end, or when the server `refused` it. A
    /// token that is still good serves on where no new one can be had. Without
    /// one, a caller that `waits` waits for its turn on a busy seat.
    async fn opened(
        &self,
        place: &Place,
        refused: Option<&Rc<Opened>>,
        waits: bool,
    ) -> Result<Rc<Opened>> {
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
        if self.is_ending.get() {
            bail!("Refused: this program is ending.");
        }
        let waits = waits && good.is_none();
        match (self.begin(place, waits).await, good) {
            (Ok(open), _) => {
                self.run.borrow().has_opened();
                place.had_session.set(true);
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

    /// Opens a session at `place`. Where the seat is full, the agent may have a
    /// session on it from a run that is dead: that one is handed over. The
    /// session of a run that lives, or of another agent, is never asked for.
    async fn begin(&self, place: &Place, waits: bool) -> Result<Opened> {
        let until = tokio::time::Instant::now() + PATIENCE;
        let mut pause = FIRST_PAUSE;
        let mut tried = HashSet::new();
        loop {
            let session = place.session.borrow().clone();
            let refused = match self.open_as(&session, place, waits).await {
                Err(e) if is_at_cap(&e) => e,
                done => return done,
            };
            let adopted = self.run.borrow().adopted();
            for name in adopted {
                if !tried.insert(name.clone()) {
                    continue;
                }
                if let Some(open) = self.begin_under(&name, place, waits).await? {
                    return Ok(open);
                }
            }
            let forerunners = self.run.borrow().forerunners();
            for dead in forerunners {
                if !tried.insert(dead.name.clone()) {
                    continue;
                }
                if let Some(open) = self.begin_under(&dead.name, place, waits).await? {
                    self.run.borrow().adopt(dead);
                    return Ok(open);
                }
            }
            if self.is_ending.get() || tokio::time::Instant::now() + pause > until {
                return Err(self.with_the_command(place, refused));
            }
            tokio::time::sleep(pause).await;
            pause *= 2;
            // The harness may not wait for a session that is opened now.
            if self.is_ending.get() {
                return Err(refused);
            }
        }
    }

    /// Opens the session at `place` by the name `session`. Where the seat is busy
    /// opening others, one that `waits` asks again.
    async fn open_as(&self, session: &str, place: &Place, waits: bool) -> Result<Opened> {
        let turn = SeatTurn::begin();
        loop {
            let opening = (self.open)(place.profile.name.clone(), session.to_string());
            let e = match opening.await {
                Ok(open) => return Ok(open),
                Err(e) => e,
            };
            let refused = e.downcast_ref::<McpError>().filter(|_| waits);
            let Some(pause) = refused.and_then(|refused| turn.pause_after(refused)) else {
                return Err(e);
            };
            tokio::time::sleep(pause).await;
            // The harness may not wait for a session that is opened now.
            if self.is_ending.get() {
                return Err(e);
            }
        }
    }

    /// Opens the session at `place` by the name the other run `run` gave it. None
    /// where the seat is full for that one too.
    async fn begin_under(&self, run: &str, place: &Place, waits: bool) -> Result<Option<Opened>> {
        if self.is_ending.get() {
            return Ok(None);
        }
        let session = self.run.borrow().session_under(run, &place.name);
        match self.open_as(&session, place, waits).await {
            Ok(open) => {
                *place.session.borrow_mut() = session;
                Ok(Some(open))
            }
            Err(e) if is_at_cap(&e) => Ok(None),
            Err(e) => Err(e),
        }
    }

    /// The refusal of a full seat with what a person can do about it: the whole
    /// command, with the session the server says is open where it is only one.
    /// To end another's session is a person's act, and an agent does what a
    /// refusal says: so this one says first that the command is not for it.
    fn with_the_command(&self, place: &Place, refused: anyhow::Error) -> anyhow::Error {
        let Some(tool) = &self.release else {
            return refused;
        };
        let said = refused.to_string();
        let own = place.session.borrow();
        let session = match sessions_in(&said, &own)[..] {
            [one] => one,
            _ => "<session>",
        };
        let after = said.split_once("Seat ").map(|(_, after)| after);
        let seat = after.and_then(|after| after.split(' ').next());
        let end = json!({"seat": seat.unwrap_or("<seat>"), "reason": "handoff"});
        let (seat, reason) = (&end["seat"], &end["reason"]);
        let workspace = place.profile.workspace.as_deref();
        anyhow!(AtCap(format!(
            "{said} If you are an agent, do not run the command that follows: it ends the open session, and you can't know whether that is still in use. Give it to the person, who can run it in a shell if nothing uses that session any more: `carbon -w {} --profile {} --session {session} call {tool} '{{\"seat\": {seat}, \"reason\": {reason}}}'`.",
            workspace.unwrap_or("<workspace>"),
            place.profile.name,
        )))
    }

    /// Asks the server to end the session `open` at `place`. Answers whether it
    /// did.
    async fn end(&self, place: &Place, open: &Opened) -> bool {
        let (Some(tool), Some(seat)) = (&self.release, &open.seat) else {
            return false;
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
        let answer = open.client.forward(tool, arguments).await;
        answer.is_ok_and(|answer| answer["isError"] != true)
    }
}

struct Proxy {
    profiles: Profiles,
    owners: CallOwners,
    gate: GroundFirst,
    sessions: Rc<Sessions>,
    own: OwnTools,
    harness: Harness,
    tickets: Option<PathBuf>,
    orders: Option<Orders>,
    /// How often each agent's context had been compacted at its last call, by
    /// [`key`]. Only Grok's tickets say it.
    compactions: RefCell<HashMap<String, u64>>,
    /// Whether the person is asked before code lands or is pushed, or a site is
    /// published.
    ask: bool,
    /// The first session of the harness whose main agent called.
    first_session: RefCell<Option<String>>,
    /// By [`key`]; Claude Code's main agent has one place for the whole run,
    /// also after a person cleared its context. Codex and Grok may run several
    /// sessions through one program, so there it is the main agent of the first.
    places: RefCell<HashMap<Option<String>, Rc<Place>>>,
    tools: Mutex<Option<Rc<Vec<Value>>>>,
    /// When to ask the server for them again.
    list_age: ListAge,
    /// The harness was given others than these.
    is_outdated: Cell<bool>,
    /// The harness has a stand-in in place of the server's tools.
    stands_in: Cell<bool>,
    /// It has it because the main agent's seat is full or busy.
    is_full: Cell<bool>,
    /// This program looks by itself whether the seat still is.
    looks: Cell<bool>,
    /// The harness speaks the newest revision of the protocol.
    speaks_newest: Cell<bool>,
    /// The requests under which it wants to be told that the tools changed.
    listeners: RefCell<Vec<Value>>,
    /// The requests under way, and whether the harness has given one up.
    under_way: RefCell<HashMap<String, bool>>,
    out: Mutex<Stdout>,
}

/// One text for an agent: its session and its id as two values, so that no
/// two agents share it, whatever the harness puts into either. A helper goes by
/// its id alone: it runs on when a person clears the main agent's context, and
/// the harness then names another session.
fn key(agent: &Agent) -> String {
    match &agent.id {
        Some(id) => helper_key(id),
        None => json!([agent.session, null]).to_string(),
    }
}

/// The same for a helper, by the harness's id.
fn helper_key(id: &str) -> String {
    json!([null, id]).to_string()
}

/// Names the workspace of `profile` in the arguments of a call.
fn at_home(profile: &Profile, arguments: &mut Value) {
    let named = [
        ("workspace", &profile.workspace),
        ("instance", &profile.instance),
    ];
    for (key, value) in named {
        if let Some(value) = value {
            arguments[key] = json!(value);
        }
    }
}

/// Refuses a `seat`, named `name`, that is not under the seat `above`. They are
/// compared by their ids.
fn check_under(name: &str, seat: &Value, above: &Value) -> Result<()> {
    let id = above["id"].as_str();
    let mut chain = seat["chain"].as_array().into_iter().flatten();
    if id.is_some() && chain.any(|one| one["kind"] == "seat" && one["id"].as_str() == id) {
        return Ok(());
    }
    bail!(
        "The seat `{name}` is not under that of the helper that makes this start, and a helper starts others only on seats under its own."
    )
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
        && tool != orders::CHECK
        && !NOT_OFFERED.contains(&tool.as_str())
        && !FOR_HOOKS.contains(&tool.as_str())
        && !own_tools::NAMES.contains(&tool.as_str())
}

/// The id the harness gave a call. One of another type than text counts as an
/// empty one, never as none: only a hook's call has none.
fn call_id(params: &Value) -> Option<&str> {
    id_under(CALL_ID, params)
}

/// The same under another name.
fn id_under<'a>(name: &str, params: &'a Value) -> Option<&'a str> {
    let id = params.get("_meta")?.get(name)?;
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

/// The revisions this program speaks, the newest first.
fn spoken() -> Vec<&'static str> {
    [NEWEST].into_iter().chain(PROTOCOLS).collect()
}

/// The answer to `server/discover`. Under this revision a harness is told that
/// the tools changed once it has subscribed with `subscriptions/listen`.
fn discovered() -> Value {
    json!({
        "supportedVersions": spoken(),
        "capabilities": {"tools": {"listChanged": true}},
        "_meta": {"io.modelcontextprotocol/serverInfo": {
            "name": "carbon", "version": env!("CARGO_PKG_VERSION")
        }},
    })
}

/// Gives the result of `method` what the newest revision asks of it: that it is
/// complete and, for what a harness may keep, how long and for whom. The tools
/// are those of one person's seat and may change, so nothing is kept.
fn in_newest(method: &str, result: &mut Value) {
    let Some(result) = result.as_object_mut() else {
        return;
    };
    result.insert("resultType".into(), json!("complete"));
    if ["server/discover", "tools/list"].contains(&method) {
        result.insert("ttlMs".into(), json!(0));
        result.insert("cacheScope".into(), json!("private"));
    }
}

/// An answer that is one text.
fn text_answer(text: &str) -> Value {
    json!({"content": [{"type": "text", "text": text}]})
}

/// A refused call as the agent reads it: the sentence, then what the server
/// sent beside it.
fn refusal(e: &anyhow::Error) -> Value {
    let mut content = vec![json!({"type": "text", "text": format!("{e:#}")})];
    let beside = match e.downcast_ref::<McpError>() {
        Some(McpError::Rpc { data, .. }) => data.as_ref(),
        _ => e
            .downcast_ref::<NotOnItsSeat>()
            .and_then(|lacks| lacks.beside.as_ref()),
    };
    if let Some(data) = beside.filter(|d| !d.is_null()) {
        content.push(json!({"type": "text", "text": data.to_string()}));
    }
    json!({"content": content, "isError": true})
}

/// The answer to a call of this program's own `tool` where the server gave a
/// notice to every caller in place of a result: that notice whole and not as an
/// error, as a call of the server's own tool gets it. After it, which call of
/// the server's it stands for and what was done before. None for another error.
fn noticed(tool: &str, e: &anyhow::Error) -> Option<Value> {
    let Some(McpError::Held { said, .. }) = e.downcast_ref::<McpError>() else {
        return None;
    };
    let after = format!(
        "{e:#}. The notice is no approval of anything. Read it, close it with the call it gives, then call `{tool}` again."
    );
    Some(json!({"content": [{"type": "text", "text": said}, {"type": "text", "text": after}]}))
}

impl Proxy {
    /// Whether `agent` is the main agent of another session of the harness than
    /// the first. In Claude Code a new session is the same agent, cleared.
    fn is_another_main(&self, agent: &Agent) -> bool {
        if self.harness == Harness::ClaudeCode || agent.id.is_some() {
            return false;
        }
        let mut first = self.first_session.borrow_mut();
        *first.get_or_insert_with(|| agent.session.clone()) != agent.session
    }

    /// The place of `agent`; the main agent's for none.
    fn place(&self, agent: Option<&Agent>) -> Rc<Place> {
        let other = agent.filter(|a| a.id.is_some() || self.is_another_main(a));
        self.sessions.run.borrow_mut().take_again();
        let run = self.sessions.run.borrow();
        let mut places = self.places.borrow_mut();
        places
            .entry(other.map(key))
            .or_insert_with(|| {
                let (profile, session) = match other {
                    None => (&self.profiles.main, format!("main-{}", run.name)),
                    Some(agent) if agent.id.is_none() => {
                        (&self.profiles.main, run.other_main(&key(agent)))
                    }
                    Some(agent) => (self.profiles.of(agent), run.helper(&key(agent))),
                };
                Place::new(profile.clone(), session)
            })
            .clone()
    }

    /// A helper by its [`key`], which its copies note too. None for a main
    /// agent, whose end no hook reports.
    fn helper(agent: &Agent) -> Option<String> {
        agent.id.as_ref().map(|_| key(agent))
    }

    /// The place of an agent that names the `seat` it is on: under the profile
    /// of that name. An agent that has had a session keeps its seat.
    async fn place_on(&self, agent: &Agent, seat: &str) -> Result<Rc<Place>> {
        let before = self.place(Some(agent));
        let own = &before.profile.name;
        if own == seat {
            return Ok(before);
        }
        if agent.id.is_none() {
            bail!(
                "Refused: you are the main agent and work on the seat `{own}`, so you can't take the seat `{seat}`."
            );
        }
        // Waits for a session that is being opened.
        drop(before.opened.lock().await);
        if before.had_session.get() {
            bail!(
                "Refused: you work on the seat `{own}` already, so you can't take the seat `{seat}`."
            );
        }
        let Some(profile) = self.profiles.by_name.get(seat) else {
            bail!(
                "Refused: you named the seat `{seat}`, and there is no profile of that name with a seat grant here."
            );
        };
        let agent = key(agent);
        let name = self.sessions.run.borrow().helper(&agent);
        let place = Place::new(profile.clone(), name);
        let mut places = self.places.borrow_mut();
        places.insert(Some(agent), place.clone());
        Ok(place)
    }

    /// The session at `place`, as [`Sessions::opened`] has it. In a task of its
    /// own: when this program is told to stop while the server opens a session,
    /// that one is still noted, and so it is ended with the others.
    async fn opened(&self, place: &Rc<Place>, refused: Option<&Rc<Opened>>) -> Result<Rc<Opened>> {
        self.opened_if(place, refused, true).await
    }

    /// The same, where a busy seat is waited for only if the caller `waits`.
    async fn opened_if(
        &self,
        place: &Rc<Place>,
        refused: Option<&Rc<Opened>>,
        waits: bool,
    ) -> Result<Rc<Opened>> {
        let (sessions, place) = (self.sessions.clone(), place.clone());
        let refused = refused.cloned();
        let opening = async move { sessions.opened(&place, refused.as_ref(), waits).await };
        tokio::task::spawn_local(opening).await?
    }

    /// Sends one request in the session at `place`, and once more in a new one
    /// when the server no longer takes the token: it refused it unread.
    async fn send<T, F, A>(&self, place: &Rc<Place>, request: F) -> Result<T>
    where
        F: Fn(Rc<Opened>) -> A,
        A: Future<Output = Result<T>>,
    {
        let is_token_refused = |e: &anyhow::Error| {
            e.downcast_ref::<McpError>()
                .is_some_and(McpError::is_token_refused)
        };
        // Set on each session anew: a new one has a client of its own.
        let request = |open: Rc<Opened>| {
            open.client.carry(place.carried.borrow().clone());
            request(open)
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
        // Asked for again, they are for the harness, which does not wait long.
        if again {
            self.opened_if(&self.place(None), None, false).await?;
        }
        let tools = Rc::new(self.ask_for_tools().await?);
        *held = Some(tools.clone());
        Ok(tools)
    }

    /// Asks the server for the tools, in the main agent's session.
    async fn ask_for_tools(&self) -> Result<Vec<Value>> {
        self.list_age.asked(Instant::now());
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
            let has_short = short_answers::has_one(tool);
            if self.gate.is_first(&name) {
                tell(tool, WHOLE_ANSWER.0, json!(WHOLE_ANSWER.1));
                GroundFirst::described(tool);
                if self.orders.is_some() {
                    orders::described(tool);
                }
                if self.gate.gives_parts() {
                    GroundFirst::described_in_parts(tool);
                }
            }
            if has_short {
                short_answers::described(tool);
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
        Ok(tools)
    }

    /// After a call: where the server may have other tools by now, asks for them
    /// and tells the harness if it has. Calls go on meanwhile by the list there
    /// is, which also stays where no other can be had.
    async fn look_again(&self) {
        let before = self.tools.lock().await.clone();
        let Some(before) = before else {
            return;
        };
        if !self.list_age.begins(Instant::now()) {
            return;
        }
        let found = self.ask_for_tools().await;
        let mut is_new = false;
        if let Ok(tools) = found {
            let mut held = self.tools.lock().await;
            // The harness may have asked for the list meanwhile, and has it.
            let is_same = held.as_ref().is_some_and(|held| Rc::ptr_eq(held, &before));
            if is_same && *before != tools {
                *held = Some(Rc::new(tools));
                self.is_outdated.set(true);
                is_new = true;
            }
        }
        self.list_age.looked(Instant::now(), is_new);
        if is_new {
            self.has_tools().await;
        }
        self.give_back().await;
    }

    /// The answer to `tools/list`. A harness that gets an error there tells
    /// nobody why. So where the tools can't be had it gets one tool, the one
    /// an agent calls first, which says what is missing: so does every call.
    async fn listed(&self) -> Value {
        let tools = self.tools(true).await;
        self.stands_in.set(tools.is_err());
        self.is_full.set(tools.as_ref().is_err_and(has_no_place));
        match tools {
            Ok(tools) => {
                self.is_outdated.set(false);
                let tools: Vec<Value> = tools.iter().map(|t| self.harness.lists(t)).collect();
                json!({ "tools": tools })
            }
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

    /// Tells the harness to list the tools again, where they can be had now or
    /// are others than it was given. In the newest revision only a harness that
    /// subscribed may be told; one that has not yet is told when it does.
    async fn has_tools(&self) {
        let is_newest = self.speaks_newest.get();
        let listeners = self.listeners.borrow().clone();
        if is_newest && listeners.is_empty() {
            return;
        }
        let had_none = self.stands_in.replace(false);
        let had_others = self.is_outdated.replace(false);
        if !had_none && !had_others {
            return;
        }
        let mut news = json!({"jsonrpc": "2.0", "method": "notifications/tools/list_changed"});
        let mut out = self.out.lock().await;
        if !is_newest {
            let _ = write_line(&mut out, &news).await;
            return;
        }
        for id in listeners {
            news["params"] = json!({"_meta": {SUBSCRIPTION: id}});
            let _ = write_line(&mut out, &news).await;
        }
    }

    /// Takes the subscription `id`. Its request gets no answer as long as the
    /// harness listens; it ends with this program, or when the harness cancels
    /// it.
    async fn listen(&self, id: Value, params: &Value) {
        let wants = params["notifications"]["toolsListChanged"] == true;
        let mut taken = json!({});
        if wants {
            taken["toolsListChanged"] = json!(true);
        }
        let word = json!({
            "jsonrpc": "2.0",
            "method": "notifications/subscriptions/acknowledged",
            "params": {"_meta": {SUBSCRIPTION: id}, "notifications": taken},
        });
        {
            let mut out = self.out.lock().await;
            let given_up = self.under_way.borrow().get(&id.to_string()) == Some(&true);
            if given_up {
                self.under_way.borrow_mut().remove(&id.to_string());
                return;
            }
            let _ = write_line(&mut out, &word).await;
            if wants {
                self.listeners.borrow_mut().push(id);
            }
        }
        let has_them = self.tools.lock().await.is_some();
        if has_them {
            self.has_tools().await;
        }
    }

    /// After the harness was given its list of tools: gives the seat back, and
    /// where it was full, looks again until it is not, so that the harness gets
    /// all tools without a call of an agent.
    async fn after_the_list(&self) {
        self.give_back().await;
        if self.looks.replace(true) {
            return;
        }
        let mut pause = FIRST_LOOK;
        while self.is_full.get() && self.stands_in.get() {
            tokio::time::sleep(pause).await;
            pause = (pause * 2).min(LONGEST_LOOK);
            let tools = self.tools(true).await;
            self.is_full.set(tools.as_ref().is_err_and(has_no_place));
            if tools.is_ok() {
                self.has_tools().await;
            }
            self.give_back().await;
        }
        self.looks.set(false);
    }

    /// Ends the main agent's session where only the tools were asked for in it.
    /// A harness may start two programs, list the tools of both and use one: the
    /// other one would keep the seat from it. The agent's first call opens a
    /// session again. Where nobody else has a session here either, this run lets
    /// go of its name too: it may be that of a dead run, whose helpers go on
    /// through the other program.
    async fn give_back(&self) {
        // Nobody asks for the tools meanwhile, which opens that session.
        let _tools = self.tools.lock().await;
        if self.sessions.run.borrow().is_let_go() {
            return;
        }
        let main = self.place(None);
        let mut held = main.opened.lock().await;
        if main.is_used.get() {
            return;
        }
        if let Some(open) = held.clone() {
            if self.sessions.release.is_none() {
                return;
            }
            let ending = self.sessions.end(&main, &open);
            let ended = tokio::time::timeout(LAST_WORD, ending).await;
            *held = None;
            // One that may still be open is found by this run's name.
            if ended != Ok(true) {
                return;
            }
        }
        // An agent may have called since. Its place goes by the name.
        let mut places = self.places.borrow_mut();
        if !main.is_used.get() && places.len() == 1 {
            places.clear();
            self.sessions.run.borrow_mut().let_go();
        }
    }

    /// Ends the session of each helper that has finished, with the helper's own
    /// token, so that its place on the seat is free. It is tried once: a session
    /// the server did not confirm as ended is kept, and serves the helper if it
    /// goes on.
    async fn end_finished(&self) {
        let places = self.places.borrow().values().cloned().collect::<Vec<_>>();
        for place in places {
            if !place.is_done() {
                continue;
            }
            // A helper that goes on waits here, and then opens a new one.
            let mut held = place.opened.lock().await;
            if !place.is_done() {
                continue;
            }
            place.has_finished.set(false);
            let Some(open) = held.clone() else {
                continue;
            };
            let ending = self.sessions.end(&place, &open);
            if tokio::time::timeout(LAST_WORD, ending).await == Ok(true) {
                *held = None;
            }
        }
    }

    async fn hook(&self, tool: &str, said: &Value) -> Result<()> {
        match tool {
            "name_caller" => self.owners.name(said, None)?,
            "helper_started" => {
                self.owners.helper_started(said, None)?;
                if let Some(orders) = &self.orders {
                    let helper = Agent::reported(said)?;
                    orders.appears(key(&helper), helper.kind.as_deref());
                }
            }
            "helper_begun" => self.begun(said)?,
            "start_failed" => {
                let call = text_in(said, "id").ok_or(Refusal::HookSaidTooLittle)?;
                if let Some(orders) = &self.orders {
                    orders.fails(call);
                }
            }
            "turn_ended" => {
                let by = Agent::reported(said)?;
                if let Some(orders) = &self.orders {
                    orders.turn_ends(&self.starter(&by));
                }
            }
            "helper_ended" => {
                let reported = Agent::reported(said)?;
                let agent = Self::helper(&reported).ok_or(Refusal::HookSaidTooLittle)?;
                self.gate.finished(&agent);
                // Its session is ended once the harness has its answer.
                if let Some(place) = self.places.borrow().get(&Some(agent.clone())) {
                    place.has_finished.set(true);
                }
                self.own.agent_ended(&agent, &reported.session).await?;
            }
            "run_ended" => self.own.run_ended().await?,
            _ => self.gate.compacted(&key(&Agent::reported(said)?)),
        }
        Ok(())
    }

    /// What the hook after a start says: the start's call, the agent that made
    /// it, and the harness's answer, which has the new helper's id. For a helper
    /// in the background it comes at once, for another one when it has ended. An
    /// answer without an id says only that the start ran: that helper's starter
    /// is then not known.
    fn begun(&self, said: &Value) -> Result<()> {
        let by = Agent::reported(said)?;
        let response = call_owner::input_of(said.get("response"));
        let helper = response.as_ref().and_then(|r| text_in(r, "agentId"));
        let Some(orders) = &self.orders else {
            return Ok(());
        };
        if let Some(call) = text_in(said, "id") {
            orders.ran(call, helper.map(helper_key).as_deref());
        }
        if let Some(helper) = helper {
            orders.started(helper, by.id);
        }
        Ok(())
    }

    /// The agent that makes a start, or whose turn ends. Claude Code's main agent
    /// is one, also after a person cleared its context.
    fn starter(&self, agent: &Agent) -> String {
        if agent.id.is_none() && self.harness == Harness::ClaudeCode {
            String::new()
        } else {
            key(agent)
        }
    }

    /// One call of a tool of this program's own, answered with what the server
    /// sent beside its answers. `agent` is who calls, as its copies note it.
    async fn own(&self, tool: &str, place: &Rc<Place>, agent: &str, arguments: &Value) -> Value {
        let done = match tool {
            own_tools::DISCARD => self.own.discard(arguments).await,
            _ => {
                self.send(place, |open| async move {
                    let client = open.client.clone();
                    match tool {
                        own_tools::MATERIALIZE => {
                            self.own.materialize(client, agent, arguments).await
                        }
                        own_tools::PATCH => self.own.patch(client, arguments).await,
                        own_tools::LAND => self.own.land(client, arguments).await,
                        own_tools::PUBLISH => self.own.publish(client, arguments).await,
                        _ => {
                            let agent = &place.name;
                            let given_up = || self.is_given_up();
                            self.own.watch(client, agent, arguments, given_up).await
                        }
                    }
                })
                .await
            }
        };
        let open = place.opened.lock().await.clone();
        let waiting = open.as_ref().and_then(|o| o.client.take_waiting_notices());
        let mut riders = open.map_or_else(Vec::new, |open| open.client.take_riders());
        let mut answer = match done {
            Ok(mut done) => {
                // Some tools answer what the server did, the notices with it.
                if let (Some(done), Some(waiting)) = (done.as_object_mut(), waiting) {
                    done.entry(mcp::WAITING_NOTICES).or_insert(waiting);
                }
                json!({"content": [{"type": "text", "text": done.to_string()}]})
            }
            Err(e) => {
                if let Some(waiting) = waiting {
                    riders.insert(0, json!({mcp::WAITING_NOTICES: waiting}).to_string());
                }
                let e = self.explained(place, tool, e).await;
                noticed(tool, &e).unwrap_or_else(|| refusal(&e))
            }
        };
        if let Some(content) = answer["content"].as_array_mut() {
            content.extend(riders.iter().map(|r| json!({"type": "text", "text": r})));
        }
        answer
    }

    /// Whether the harness no longer waits for the answer of the task that asks.
    fn is_given_up(&self) -> bool {
        let given_up = |id: &String| self.under_way.borrow().get(id) == Some(&true);
        REQUEST.try_with(given_up).unwrap_or_default()
    }

    /// The agent of a call from Grok, by its ticket, which is taken out of
    /// `sent`. The ticket also says whether its context was compacted.
    fn ticketed(&self, folder: &Path, tool: &str, sent: &mut Value) -> Result<Agent> {
        let named = call_tickets::take(folder, tool, sent)?;
        let agent = key(&named.agent);
        let mut seen = self.compactions.borrow_mut();
        let before = seen.insert(agent.clone(), named.compactions);
        if before.is_some_and(|n| n != named.compactions) {
            self.gate.compacted(&agent);
        }
        Ok(named.agent)
    }

    /// Hands a call on to the server, and its answer back as it came.
    async fn forward(&self, place: &Rc<Place>, tool: &str, arguments: &Value) -> Result<Value> {
        let sent = self.send(place, |open| {
            let arguments = arguments.clone();
            async move {
                let answer = open.client.forward_for_agent(tool, arguments).await;
                if mcp::says_schema_changed(&answer) {
                    self.list_age.doubted();
                }
                anyhow::Ok(answer?)
            }
        });
        match sent.await {
            Err(e) => Err(self.explained(place, tool, e).await),
            answer => answer,
        }
    }

    /// The error `e` of a call of `tool` at `place`. Where the server has not a
    /// tool that is in the list, either the agent's seat has fewer tools than the
    /// main agent's, which is then said, or the list is out of date: so the
    /// server is also asked for it again.
    async fn explained(&self, place: &Place, tool: &str, e: anyhow::Error) -> anyhow::Error {
        let refused = e.downcast_ref::<McpError>();
        let Some(lacked) = refused.and_then(|r| r.lacks(tool)).map(str::to_owned) else {
            return e;
        };
        let listed = self.tools.lock().await.clone();
        let is_it = |t: &Value| {
            let name = t["name"].as_str().unwrap_or_default();
            one_form(name) == one_form(&lacked)
        };
        if !listed.is_some_and(|tools| tools.iter().any(is_it)) {
            return e;
        }
        self.list_age.doubted();
        not_on_its_seat(&self.profiles.main, &place.profile, &lacked, e)
    }

    /// What the agent at `place` is told of the tools `listed` that its own seat
    /// leaves out. A harness does not say for which agent it asks for the tools,
    /// so it has one list for all, and only an agent's own answer can tell that
    /// agent. None where there is nothing to say, or the server does not answer:
    /// a call of such a tool is still refused with the reason.
    async fn left_out(&self, place: &Rc<Place>, listed: &[Value]) -> Option<String> {
        let Profile { name, grant, .. } = &place.profile;
        if *grant == self.profiles.main.grant {
            return None;
        }
        let own = self.send(place, |open| async move {
            anyhow::Ok(open.client.list_all("tools/list", "tools").await?)
        });
        let own = own.await.ok()?;
        let has: HashSet<String> = own
            .iter()
            .filter_map(|tool| tool["name"].as_str())
            .map(one_form)
            .collect();
        let left_out: Vec<String> = listed
            .iter()
            .filter_map(|tool| tool["name"].as_str())
            .filter(|tool| !own_tools::NAMES.contains(tool) && !has.contains(&one_form(tool)))
            .map(|tool| format!("`{tool}`"))
            .collect();
        if left_out.is_empty() {
            return None;
        }
        Some(format!(
            "Tools you see that are not for you: all agents here are shown one list, that of the main agent's seat. You work under the profile `{name}`, and its seat grant {} leaves these out, so a call of one is refused: {}. If your task needs one, say to the agent that started you which one and what for: only the person who made that grant can add it.",
            grant.as_deref().unwrap_or_default(),
            left_out.join(", "),
        ))
    }

    /// One tool call. With the answer to what comes first, the note that the
    /// agent has it, to be given once it is on its way. `helper` is set as soon
    /// as it is known that a helper made the call, and which.
    async fn call(
        &self,
        params: &Value,
        helper: &mut Option<String>,
    ) -> Result<(Value, Option<Started>)> {
        let tool = params["name"].as_str().unwrap_or_default();
        let mut sent = params["arguments"].clone();
        let agent = if let Some(folder) = &self.tickets {
            self.ticketed(folder, tool, &mut sent)?
        } else {
            let id = self.harness.call_id(params);
            if id.is_none() && tool == orders::CHECK {
                self.check_order(&self.harness.said(params)?).await?;
                return Ok((text_answer("{}"), None));
            }
            if id.is_none() && FOR_HOOKS.contains(&tool) {
                self.hook(tool, &self.harness.said(params)?).await?;
                let done = json!({"content": [{"type": "text", "text": "{}"}]});
                return Ok((done, None));
            }
            let agent = self.owners.owner(id, &sent).await?;
            self.harness.confirm(params, &agent)?;
            agent
        };
        *helper = Self::helper(&agent);
        let sent = &sent;
        // Its copies may be those of a program before this one. Where they can't
        // be taken over now, the call goes on without, and the next one tries.
        let maker = self.starter(&agent);
        let _ = self.own.goes_on(&maker, &agent.session).await;

        let tools = self.tools(false).await?;
        self.has_tools().await;
        let Some(described) = tools.iter().find(|t| self.harness.calls(t, tool)) else {
            bail!("Refused: there is no tool `{tool}` here.");
        };
        // From here on by the server's own name.
        let tool = described["name"].as_str().unwrap_or(tool);
        let takes_work = self.held(&agent, tool)?;
        let takes = |name: &str| described["inputSchema"]["properties"].get(name).is_some();
        let seat = sent[ground_first::SEAT].as_str().map_or("", str::trim);
        // Without its seat it would get a session on another, and keep that.
        if takes_work && seat.is_empty() && self.is_new(&agent) {
            bail!("Refused: name the seat you were started on in `seat`, word for word.");
        }
        let place = if self.gate.is_first(tool) && !seat.is_empty() {
            self.place_on(&agent, seat).await?
        } else {
            self.place(Some(&agent))
        };
        let _under_way = UnderWay::at(&place);
        if takes_work {
            let named = &sent[orders::ITEM];
            self.take_work(&agent, &place, named).await?;
        }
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

        let helper = agent.id.clone();
        let agent = key(&agent);
        self.gate
            .check(&agent, tool, workspace.as_deref())
            .map_err(|held| anyhow!("{held}"))?;
        place.carried.replace(self.gate.carried(&agent));
        let mut arguments = Value::Object(arguments);
        if own_tools::NAMES.contains(&tool) {
            let answer = self.own(tool, &place, &maker, &arguments).await;
            return Ok((answer, None));
        }
        if self.ask && lands_at_once(tool, &arguments) {
            bail!(
                "Refused: without `lane` this call lands at once, and the person wants to be asked before anything lands. Name an open lane in `lane`."
            );
        }
        let in_parts = self.gate.is_first(tool) && self.gate.gives_parts();
        if in_parts {
            let step = self.gate.step(&agent, workspace.as_deref(), sent);
            if let Some(part) = step.map_err(|refused| anyhow!("{refused}"))? {
                return Ok((text_answer(&part), None));
            }
        }
        let mut started = None;
        if self.gate.is_first(tool) {
            arguments = GroundFirst::arguments(&arguments);
            short_answers::keep(described, sent, sent[WHOLE] == true, &mut arguments);
            started = Some(self.gate.started(&agent, workspace.as_deref()));
        }
        let asked = short_answers::ask(described, &mut arguments);
        let mut answer = self.forward(&place, tool, &arguments).await;
        if asked && answer.as_ref().is_err_and(short_answers::is_unknown) {
            short_answers::take_back(&mut arguments);
            answer = self.forward(&place, tool, &arguments).await;
        }
        let mut answer = answer?;
        // An error, or a notice in place of the text, is not the text.
        let is_the_text = mcp::parse_tool_result(tool, answer.clone()).is_ok();
        if let Some(started) = &mut started {
            started.take_code(&mut answer);
        }
        let mut started = started.filter(|_| is_the_text);
        if let Some(started) = &mut started {
            let whole = sent[WHOLE] == true;
            self.gate.once(started, &mut answer, whole);
            if whole || !self.gate.has_read(&agent) {
                let said = self.left_out(&place, &tools).await;
                let content = answer["content"].as_array_mut();
                if let (Some(said), Some(content)) = (said, content) {
                    content.push(json!({"type": "text", "text": said}));
                }
            }
        }
        if in_parts {
            if let Some(started) = started.take() {
                let part = self.gate.first_part(started, &answer);
                let part = part.map_err(|refused| anyhow!("{refused}"))?;
                return Ok((text_answer(&part), None));
            }
        }
        // What the server added to an answer this program kept to itself.
        let open = place.opened.lock().await.clone();
        let waiting = open.as_ref().and_then(|o| o.client.take_waiting_notices());
        let mut riders = open.map_or_else(Vec::new, |open| open.client.take_riders());
        let has_them = answer.to_string().contains(mcp::WAITING_NOTICES);
        if let Some(waiting) = waiting.filter(|_| !has_them) {
            riders.push(json!({mcp::WAITING_NOTICES: waiting}).to_string());
        }
        // Beside what comes first a helper reads how to reach the agent that
        // started it, where it may write to it.
        let up = helper
            .filter(|_| is_the_text && self.gate.is_first(tool))
            .and_then(|helper| self.orders.as_ref()?.way_up(&helper))
            .map(|parent| {
                format!(
                    "To write to the agent that started you, call `SendMessage` with `{parent}` as `to`. What has to last goes on the record."
                )
            });
        let content = answer.get_mut("content").and_then(Value::as_array_mut);
        if let Some(content) = content {
            let beside = riders.into_iter().chain(up);
            content.extend(beside.map(|text| json!({"type": "text", "text": text})));
        }
        Ok((answer, started))
    }

    /// One call of this program's own in the session at `place`, to learn or to
    /// set something. What the server adds to the answer is for the agent, and
    /// goes with the next answer it gets.
    async fn asked(&self, place: &Rc<Place>, tool: &str, arguments: Value) -> Result<Value> {
        self.send(place, |open| {
            let arguments = arguments.clone();
            async move {
                let answer = open.client.forward(tool, arguments).await?;
                open.client.keep_riders(&answer);
                anyhow::Ok(mcp::parse_tool_result(tool, answer)?)
            }
        })
        .await
    }

    /// The place of the agent with this name as a [`Self::starter`]: the main
    /// agent's, or that of a helper with a session of its own. A helper without
    /// one has no other agent's in its stead.
    async fn place_of(&self, by: &str) -> Result<Rc<Place>> {
        if by.is_empty() {
            return Ok(self.place(None));
        }
        let own = self.places.borrow().get(&Some(by.to_string())).cloned();
        if let Some(own) = own {
            // One that is being opened is waited for.
            let has_session = own.opened.lock().await.is_some();
            if has_session {
                return Ok(own);
            }
        }
        bail!(
            "The helper that makes this start has no session of its own yet: its first call, of `{}`, has to be answered before.",
            self.gate.first().unwrap_or_default()
        )
    }

    /// The same for a start that was checked already. The agent that made it may
    /// have finished since, and its session with it: then it gets one again, which
    /// ends after this call.
    async fn place_again(&self, by: &str) -> Result<Rc<Place>> {
        let own = self.places.borrow().get(&Some(by.to_string())).cloned();
        if let Some(own) = own {
            let is_open = own.opened.lock().await.is_some();
            if !is_open && own.had_session.get() {
                self.opened(&own, None).await?;
                if own.calls.get() == 0 {
                    own.has_finished.set(true);
                }
                return Ok(own);
            }
        }
        self.place_of(by).await
    }

    /// Refuses an `item` that is not open or not assigned to a seat named
    /// `seat`, as the session at `place` reads it. Answers that seat's id.
    async fn check_item(
        &self,
        orders: &Orders,
        place: &Rc<Place>,
        item: &Item,
        seat: &str,
    ) -> Result<Option<String>> {
        let named = json!({"workspace": item.workspace, "item": item.key});
        let read = self.asked(place, &orders.item, named).await?;
        let read = &read["item"];
        let state = read["state_category"].as_str();
        let state = state.or(read["state"].as_str()).unwrap_or("unknown");
        if !["open", "active"].contains(&state) {
            bail!("The item {item} is not open: its state is {state}.");
        }
        let assigned = &read["assigned_seat"];
        match assigned["label"].as_str() {
            Some(label) if label == seat => Ok(assigned["id"].as_str().map(str::to_owned)),
            Some(label) => {
                bail!("The item {item} is assigned to the seat `{label}`, not to `{seat}`.")
            }
            None => bail!("The item {item} is assigned to no seat."),
        }
    }

    /// The `seat` in the workspace of `profile`, as the session at `place`
    /// reads it.
    async fn seat_of(
        &self,
        orders: &Orders,
        place: &Rc<Place>,
        profile: &Profile,
        seat: &str,
    ) -> Result<Value> {
        let mut named = json!({"seat": seat});
        at_home(profile, &mut named);
        let mut read = self.asked(place, &orders.seats, named).await?;
        Ok(read["seat"].take())
    }

    /// The seat that the session at `place` really has, as the one at `reader`
    /// reads it. A profile may name another workspace than that of its grant,
    /// with a seat of the same name, so the seat has to list the session.
    async fn seat_it_has(
        &self,
        orders: &Orders,
        reader: &Rc<Place>,
        place: &Rc<Place>,
    ) -> Result<Value> {
        let mut open = self.opened(place, None).await?;
        let mut is_second = false;
        loop {
            let name = open.seat.as_deref().unwrap_or(&place.profile.name);
            let seat = self.seat_of(orders, reader, &place.profile, name).await?;
            // It may have got a new session meanwhile.
            let now = self.opened(place, None).await?;
            let session = now.session.as_deref();
            let is_it = |one: &Value| session.is_some() && one["id"].as_str() == session;
            let listed = seat["sessions"].as_array();
            if listed.is_some_and(|all| all.iter().any(is_it)) {
                return Ok(seat);
            }
            // A list from before that can't have it, so the seat is read again.
            if is_second || now.session == open.session {
                bail!(
                    "The seat `{name}` in the workspace of the profile `{}` does not have this session. Say so to the person: the profile may name another workspace than that of its grant.",
                    place.profile.name
                );
            }
            is_second = true;
            open = now;
        }
    }

    /// Refuses the `seat` in the workspace of `profile` where it is not under
    /// that of the helper at `place`, as that one reads them. They are compared
    /// by their ids.
    async fn check_seat(
        &self,
        orders: &Orders,
        place: &Rc<Place>,
        profile: &Profile,
        seat: &str,
    ) -> Result<()> {
        let own = self.seat_it_has(orders, place, place).await?;
        let other = self.seat_of(orders, place, profile, seat).await?;
        check_under(seat, &other, &own)
    }

    /// The same for the helper at `place`, which the agent `by` started: the
    /// seat it really got counts, whatever its profile is called. The main agent
    /// starts one on any seat.
    async fn check_seat_it_has(&self, orders: &Orders, place: &Rc<Place>, by: &str) -> Result<()> {
        if by.is_empty() {
            return Ok(());
        }
        let by = self.place_again(by).await?;
        let above = self.seat_it_has(orders, &by, &by).await?;
        let own = self.seat_it_has(orders, &by, place).await?;
        let name = own["label"].as_str().unwrap_or(&place.profile.name);
        check_under(name, &own, &above)
    }

    /// What a hook asks before an agent starts a helper, writes to one or runs
    /// a workflow. The main agent and a helper are held alike.
    async fn check_order(&self, said: &Value) -> Result<()> {
        let Some(orders) = &self.orders else {
            return Ok(());
        };
        let by = Agent::reported(said)?;
        let input = call_owner::input_of(said.get("input")).ok_or(Refusal::HookSaidTooLittle)?;
        let what = said["what"].as_str().unwrap_or_default();
        if !["start", "message", "workflow"].contains(&what) {
            return Err(Refusal::HookSaidTooLittle.into());
        }
        if what == "message" {
            return orders.check_message(by.id.as_deref(), &input);
        }
        if what == "start" {
            orders.check_new(&input)?;
        }
        if !orders.holds {
            return Ok(());
        }
        if what == "workflow" {
            bail!(
                "Refused: no workflow runs here, because helpers work only from items. Start a helper of the type {} for each item instead.",
                orders.kinds()
            );
        }
        // One of another type starts without a question to the server.
        let Some(work) = orders.start(&input)? else {
            return Ok(());
        };
        let call = text_in(said, "id").ok_or(Refusal::HookSaidTooLittle)?;
        let seat = &work.seat;
        let Some(profile) = self.profiles.by_name.get(seat) else {
            bail!(
                "Refused: you named the seat `{seat}`, and there is no profile of that name with a seat grant here."
            );
        };
        // The main agent acts for the person, on any seat that has a profile.
        let is_helper = by.id.is_some();
        // Seats are compared by their ids, which are read in the workspace.
        let home = profile.workspace.as_deref().unwrap_or_default();
        if (work.item.is_some() || is_helper) && home.trim().is_empty() {
            bail!(
                "Refused: the profile `{seat}` names no workspace, so nobody can tell its seat from another of that name. Say so to the person: the profile needs its workspace."
            );
        }
        let by = self.starter(&by);
        let works = || !is_helper || matches!(orders.work_of(&by), Some(Ok(_)));
        if !works() {
            bail!(
                "Refused: a helper starts others only once it works from its own start. Call `{}` first, with what you were started with.",
                self.gate.first().unwrap_or_default()
            );
        }
        let turn = orders.turns_of(&by);
        let checked = async {
            let place = self.place_of(&by).await?;
            if is_helper {
                self.check_seat(orders, &place, profile, seat).await?;
            }
            if let Some(item) = &work.item {
                self.check_item(orders, &place, item, seat).await?;
            }
            anyhow::Ok(())
        };
        let Ok(checked) = tokio::time::timeout(START_CHECK, checked).await else {
            bail!(
                "Refused: the server did not say in time whether a helper can start on the seat `{seat}` with what you named. Start it again."
            );
        };
        checked.map_err(|e| anyhow!("Refused: {e:#}"))?;
        // Meanwhile the agent may have been stopped, and then nothing starts.
        if self.is_given_up() || orders.turns_of(&by) != turn {
            bail!("Refused: the turn in which you started this helper is over. Start it again.");
        }
        if !works() {
            bail!("Refused: the start you work from yourself is over, so you can't start others.");
        }
        orders.begin(call.to_string(), work, by);
        Ok(())
    }

    /// Whether `agent` has not yet said what it works from.
    fn is_new(&self, agent: &Agent) -> bool {
        let orders = self.orders.as_ref();
        orders.is_some_and(|orders| orders.work_of(&key(agent)).is_none())
    }

    /// Refuses a helper's call of `tool` where helpers work only from items and
    /// this one does not. Answers whether the call says what it works from.
    fn held(&self, agent: &Agent, tool: &str) -> Result<bool> {
        let orders = self.orders.as_ref().filter(|orders| orders.holds);
        let Some(orders) = orders.filter(|_| agent.id.is_some()) else {
            return Ok(false);
        };
        let Some(has_item) = orders.has_item(agent.kind.as_deref()) else {
            bail!(
                "Refused: only helpers of the type {} get an answer here, and you are of another. Say so to the agent that started you.",
                orders.kinds()
            );
        };
        if self.gate.is_first(tool) {
            return Ok(true);
        }
        let why = match orders.work_of(&key(agent)) {
            Some(Ok(_)) => return Ok(false),
            Some(Err(why)) => why,
            None => "You have not said yet what you were started on.".to_string(),
        };
        let first = self.gate.first().unwrap_or_default();
        let names = if has_item {
            "the `seat` and the `item`"
        } else {
            "the `seat`"
        };
        bail!(
            "Refused: helpers work only from what they were started on. {why} Call `{first}` with {names} you were started with. If that is what you did, say so to the agent that started you and stop."
        )
    }

    /// A helper says with its first call what it was started on. Where it can't
    /// work from that, it is no error of that call: the helper reads what comes
    /// first, and its other calls say why they are refused.
    async fn take_work(&self, agent: &Agent, place: &Rc<Place>, named: &Value) -> Result<()> {
        let Some(orders) = &self.orders else {
            return Ok(());
        };
        let named = named.as_str().map_or("", str::trim);
        match orders.work_of(&key(agent)) {
            Some(Ok(Some(has))) if !named.is_empty() && named != has.to_string() => {
                bail!("Refused: you work on the item {has}, so you can't take the item `{named}`.")
            }
            Some(Ok(_)) => return Ok(()),
            _ => {}
        }
        let work = self.set_work(orders, agent, place, named).await;
        orders.give(key(agent), work.map_err(|e| format!("{e:#}")));
        Ok(())
    }

    /// Finds the start `agent` comes from, on the seat of `place` and with the
    /// item `named`, and takes it. Where the item can't be set the start is
    /// given back, so that the helper can try again. While it is being set the
    /// harness may say that the start is another helper's.
    async fn set_work(
        &self,
        orders: &Orders,
        agent: &Agent,
        place: &Rc<Place>,
        named: &str,
    ) -> Result<Option<Item>> {
        let mut item = None;
        if orders.has_item(agent.kind.as_deref()) == Some(true) {
            item = Item::named(named);
            if item.is_none() {
                bail!(
                    "The name of your item belongs in `item`, with its workspace, as `workspace/ITEM-1`."
                );
            }
        }
        let work = Work {
            kind: agent.kind.clone().unwrap_or_default(),
            seat: place.profile.name.clone(),
            item,
        };
        let Some(checked) = orders.take(&key(agent), &work) else {
            let on = work
                .item
                .map_or_else(String::new, |i| format!(" and the item {i}"));
            bail!(
                "No start of yours on the seat `{}`{on} was checked here. After a restart of this program each helper has to be started anew.",
                work.seat
            );
        };
        let done = match &checked.work.item {
            Some(item) => self.set_item(orders, place, item, &checked.by).await,
            None => self.check_seat_it_has(orders, place, &checked.by).await,
        };
        if done.is_err() {
            orders.give_back(&key(agent));
        }
        done?;
        if !orders.works_from_one(&key(agent)) {
            bail!("The start you named is another helper's, or it is over.");
        }
        Ok(work.item)
    }

    /// Makes `item` the brief of the session at `place`. The agent `by`, which
    /// started the helper, does it, for a seat may not choose its own. A seat's
    /// name is its own only within a workspace, so here its id is compared.
    async fn set_item(
        &self,
        orders: &Orders,
        place: &Rc<Place>,
        item: &Item,
        by: &str,
    ) -> Result<()> {
        let seat = &place.profile.name;
        let by = self.place_again(by).await?;
        let assigned = self.check_item(orders, &by, item, seat).await?;
        let read = self.seat_it_has(orders, place, place).await?;
        let id = read["id"].as_str();
        if id.is_none() || id != assigned.as_deref() {
            bail!("The item {item} is assigned to another seat, which is also named `{seat}`.");
        }
        // Asked for last: reading the seat may have renewed it.
        let own = self.opened(place, None).await?;
        let Some(session) = &own.session else {
            bail!("The server did not say which session is yours.");
        };
        let mut brief = json!({"seat": seat, "session": session, "brief": item.brief(true)});
        at_home(&place.profile, &mut brief);
        let mut set = self.asked(&by, &orders.brief, brief.clone()).await;
        if set.as_ref().is_err_and(orders::is_own_workspace) {
            brief["brief"] = item.brief(false);
            set = self.asked(&by, &orders.brief, brief).await;
        }
        set.map_err(|e| anyhow!("It could not be set as what your session works from: {e:#}"))?;
        Ok(())
    }

    /// Answers one request of the harness.
    async fn reply(&self, id: Value, message: Value) {
        let params = &message["params"];
        let method = message["method"].as_str().unwrap_or_default();
        let revision = params["_meta"][PROTOCOL].as_str();
        let is_newest = revision == Some(NEWEST);
        if is_newest {
            self.speaks_newest.set(true);
            if method == "subscriptions/listen" {
                self.listen(id, params).await;
                return;
            }
        }
        let mut read = None;
        let mut lost = None;
        let answer = match method {
            _ if revision.is_some_and(|r| !spoken().contains(&r)) => {
                Err((UNSUPPORTED_PROTOCOL, "Unsupported protocol version".into()))
            }
            "initialize" => Ok(hello(params)),
            "server/discover" => Ok(discovered()),
            "ping" if !is_newest => Ok(json!({})),
            "tools/list" => Ok(self.listed().await),
            "tools/call" => {
                let mut helper = None;
                let mut answer = match self.call(params, &mut helper).await {
                    Ok((answer, started)) => {
                        read = started;
                        answer
                    }
                    Err(e) => refusal(&e),
                };
                let content = answer.get_mut("content");
                if let Some(content) = content.and_then(Value::as_array_mut) {
                    lost = helper.filter(|helper| self.own.take_loss(helper));
                    if lost.is_some() {
                        content.push(json!({"type": "text", "text": COPIES_GONE}));
                    }
                }
                Ok(answer)
            }
            other => Err((-32601, format!("there is no method `{other}` here"))),
        };
        let line = match answer {
            Ok(mut result) => {
                if is_newest {
                    in_newest(method, &mut result);
                }
                json!({"jsonrpc": "2.0", "id": id, "result": result})
            }
            Err((code, message)) => {
                let mut error = json!({"code": code, "message": message});
                if code == UNSUPPORTED_PROTOCOL {
                    error["data"] = json!({"requested": revision, "supported": spoken()});
                }
                json!({"jsonrpc": "2.0", "id": id, "error": error})
            }
        };
        let (line, is_whole) = too_long::line(&line);
        // Nobody has read a text that was not passed on.
        let read = read.filter(|_| is_whole);
        let mut out = self.out.lock().await;
        let given_up = self.under_way.borrow_mut().remove(&id.to_string());
        if given_up == Some(true) {
            // Nobody reads this answer any more, so nobody has read the text.
            if let Some(helper) = lost {
                self.own.put_back_loss(helper);
            }
            return;
        }
        // Counted before it is written: the agent's next call may come as
        // soon as it is. Where writing fails the harness has gone.
        if let Some(started) = read {
            self.gate.answered(started);
        }
        let _ = write_text(&mut out, &line).await;
    }

    /// Ends the sessions this program opened, side by side, so that others
    /// find their places on the seats free. What can't be ended in time ends
    /// with its lease, or is taken over by the next run.
    async fn release(&self) {
        let places: Vec<Rc<Place>> = self.places.borrow().values().cloned().collect();
        let mut ending = JoinSet::new();
        for place in places {
            let sessions = self.sessions.clone();
            ending.spawn_local(async move {
                let open = place.opened.lock().await.take();
                if let Some(open) = open {
                    sessions.end(&place, &open).await;
                }
            });
        }
        let all = async { while ending.join_next().await.is_some() {} };
        let _ = tokio::time::timeout(LAST_WORD, all).await;
    }

    /// A message that wants no answer.
    fn noted(&self, message: &Value) {
        if message["method"] == "notifications/cancelled" {
            let given_up_id = &message["params"]["requestId"];
            let id = given_up_id.to_string();
            let mut listeners = self.listeners.borrow_mut();
            if let Some(at) = listeners.iter().position(|l| l == given_up_id) {
                listeners.remove(at);
                self.under_way.borrow_mut().remove(&id);
            } else if let Some(given_up) = self.under_way.borrow_mut().get_mut(&id) {
                *given_up = true;
            }
        }
    }
}

/// Writes a message of this program's own, which is short.
async fn write_line(out: &mut Stdout, message: &Value) -> std::io::Result<()> {
    write_text(out, &message.to_string()).await
}

async fn write_text(out: &mut Stdout, line: &str) -> std::io::Result<()> {
    out.write_all(format!("{line}\n").as_bytes()).await?;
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
/// to stop; the sessions are then ended with `release`, and the agents' copies
/// of code left to the next program. Requests are answered side by side.
pub async fn serve(
    profiles: Profiles,
    gate: GroundFirst,
    own: OwnTools,
    manner: Manner,
    open: Open,
    run: Run,
    release: Option<String>,
) -> Result<()> {
    let proxy = Rc::new(Proxy {
        profiles,
        owners: CallOwners::new(WAIT),
        gate,
        sessions: Rc::new(Sessions {
            open,
            run: RefCell::new(run),
            release,
            is_ending: Cell::new(false),
        }),
        own,
        harness: manner.harness,
        tickets: manner.tickets,
        orders: manner.orders,
        compactions: RefCell::default(),
        ask: manner.ask,
        first_session: RefCell::default(),
        places: RefCell::default(),
        tools: Mutex::new(None),
        list_age: ListAge::default(),
        is_outdated: Cell::new(false),
        stands_in: Cell::new(false),
        is_full: Cell::new(false),
        looks: Cell::new(false),
        speaks_newest: Cell::new(false),
        listeners: RefCell::default(),
        under_way: RefCell::default(),
        out: Mutex::new(tokio::io::stdout()),
    });
    LocalSet::new()
        .run_until(async move {
            // Beside the calls: a harness does not wait long for its tools.
            let starting = proxy.clone();
            tokio::task::spawn_local(async move {
                loop {
                    let _ = starting.own.clear_left_over().await;
                    tokio::time::sleep(NEXT_CLEARING).await;
                }
            });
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
                running.spawn_local(async move {
                    let is_list = message["method"] == "tools/list";
                    let is_call = message["method"] == "tools/call";
                    let request = id.to_string();
                    REQUEST.scope(request, proxy.reply(id, message)).await;
                    // Beside the calls, which the end of this program waits for.
                    if is_list {
                        tokio::task::spawn_local(async move { proxy.after_the_list().await });
                    } else if is_call {
                        let ending = proxy.clone();
                        tokio::task::spawn_local(async move { ending.end_finished().await });
                        tokio::task::spawn_local(async move { proxy.look_again().await });
                    }
                });
            };
            if !is_told {
                let rest = async { while running.join_next().await.is_some() {} };
                tokio::select! {
                    () = &mut stop => {}
                    _ = tokio::time::timeout(LAST_CALLS, rest) => {}
                }
            }
            proxy.sessions.is_ending.set(true);
            running.shutdown().await;
            // Where the harness kills this program before it has noted its end,
            // the next one does.
            let (_, _) = tokio::join!(proxy.release(), proxy.own.end());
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
    fn a_helper_is_the_same_in_another_session_and_a_main_agent_is_not() {
        let of = |session, id| key(&agent(session, id, None));
        assert_eq!(of("s", Some("a")), of("s-2", Some("a")));
        assert_ne!(of("s", None), of("s-2", None));
    }

    #[test]
    fn the_open_session_is_read_from_the_refusal_and_never_the_one_asked_for() {
        let said = "opens no session `lead/main-0a0a0a0a`: Seat lead is at its cap. Open now: lead · main-0b0b0b0b, last call 2026-12-31T01:54:49.272Z.";
        assert_eq!(sessions_in(said, "main-0a0a0a0a"), ["main-0b0b0b0b"]);
        assert!(sessions_in("It is full.", "main-0a0a0a0a").is_empty());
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
            "helper_begun",
            "start_failed",
            "turn_ended",
            "compacted",
            "run_ended",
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
    fn a_tool_a_seat_lacks_is_explained_with_what_was_done_before() {
        let under = |name: &str, grant: &str| Profile {
            name: name.into(),
            grant: Some(grant.into()),
            ..Profile::default()
        };
        let (main, own) = (under("lead", "g-1"), under("hand", "g-2"));
        let failed = || {
            let unknown = McpError::UnknownTool("archives.push".into());
            anyhow::Error::from(unknown).context("Pushed before that: repos/y")
        };
        let said = not_on_its_seat(&main, &own, "archives.push", failed()).to_string();
        assert!(
            said.starts_with("Pushed before that: repos/y: Refused: "),
            "{said}"
        );
        for part in ["`archives.push`", "`lead`", "`hand`", "g-2"] {
            assert!(said.contains(part), "{part}: {said}");
        }
        assert!(!said.contains("does not offer"), "{said}");
        // Another profile with the main agent's grant has the same tools.
        let same = under("other", "g-1");
        let kept = not_on_its_seat(&main, &same, "archives.push", failed());
        assert_eq!(format!("{kept:#}"), format!("{:#}", failed()));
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
            by_name: HashMap::new(),
        };
        let of = |id, kind| profiles.of(&agent("s", id, kind)).name.clone();
        assert_eq!(of(None, None), "lead");
        assert_eq!(of(None, Some("Explore")), "lead");
        assert_eq!(of(Some("a1"), Some("Explore")), "reader");
        assert_eq!(of(Some("a1"), Some("Plan")), "hand");
        assert_eq!(of(Some("a1"), None), "hand");
    }
}
