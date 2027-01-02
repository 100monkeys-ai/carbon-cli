//! What an agent must do first (Carbon Forge ADR-0249 D3). A server may ask
//! an agent to read a workspace's grounding before it does anything else. An
//! agent that starts, or whose context was compacted, has not read it, and
//! only the program between the agent and the server can know that.
//!
//! The tool that comes first is named by whoever starts this program, as are
//! the few tools that are let through before it. Without one, nothing is held.
//!
//! An agent that calls that tool again in a workspace is given every text
//! whole, so that the text stands near its work and not far behind it. Much of
//! the answer is the same in every workspace, though. So an agent that goes
//! through several is spared a long text that the answer for another one gave it
//! minutes ago. Three fixed lists that steer nobody are given once, and again
//! when they change. This program goes by what it has given the agent, never by
//! what the agent says.
//!
//! Where the harness may cut a long answer without a word, the answer is given
//! in parts ([`crate::in_parts`]), and counts once every part has been read.
//!
//! This keeps the agent's session with the server, and all it holds there. It
//! is no rule of the server: another connection is not held by it.

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::sync::{Arc, Mutex, MutexGuard};

use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};

use crate::carried::{self, Carried, Codes};
use crate::in_parts::{self, Parts};

/// The arguments the first tool is called with. Any other could ask for less
/// than the whole text, such as one naming the version the agent has already
/// read, and lost.
const KEPT_ARGUMENTS: [&str; 2] = ["workspace", "instance"];

/// The argument with which an agent asks for all of the texts again.
pub const WHOLE: &str = "whole";

/// The argument with which an agent names the seat it is on.
pub const SEAT: &str = "seat";

/// The arguments with which an agent asks for a part, and gives back the code
/// of one.
const PART: &str = "part";
const CODE: &str = "code";

/// A text or a list shorter than this many bytes is always given.
const LONG: usize = 1000;

/// Where the lists stand that hardly ever change and steer nobody: the
/// workspaces in reach, the kinds of resources and how each act is done. All
/// else steers an agent, or may.
const FIXED: [&[&str]; 3] = [
    &["you", "workspaces"],
    &["resources"],
    &["governance", "act_modes"],
];

/// How many seconds a text counts as just given: long enough to go through
/// several workspaces, and far less than a server waits before it asks an agent
/// to read again.
const JUST_NOW: i64 = 600;

/// Whether `at` was just now. A time still to come was not: the clock was set
/// back, and nobody knows how long ago it was.
fn is_just_now(at: i64, now: i64) -> bool {
    (0..=JUST_NOW).contains(&(now - at))
}

/// Tells a text from every other, and from the same one in another place.
type Print = [u8; 32];

/// Why what an agent had read does not count any more.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
enum Loss {
    /// Its context was compacted.
    #[default]
    Compacted,
    /// It had finished, and goes on.
    Finished,
}

/// Why a call is held: what the agent has to do before it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Held {
    first: String,
    workspace: Option<String>,
    /// Set where the agent had read it once.
    lost: Option<Loss>,
    /// The answer comes in parts.
    in_parts: bool,
    /// The part whose code has to come back next, once the first was given.
    waits_for: Option<usize>,
}

impl fmt::Display for Held {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let first = &self.first;
        let of = match &self.workspace {
            Some(workspace) => format!(" for the workspace {workspace}"),
            None => String::new(),
        };
        if self.in_parts {
            let why = match (self.waits_for, self.lost) {
                (Some(_), _) => format!("you have not read all of what `{first}` answers{of}"),
                (None, Some(Loss::Compacted)) => format!(
                    "your context was compacted and what `{first}` answered{of} is gone from it"
                ),
                (None, Some(Loss::Finished)) => format!(
                    "you had finished, and what `{first}` answered{of} before that does not count any more"
                ),
                (None, None) => format!("you have not called `{first}`{of} yet"),
            };
            let with = self.waits_for.map_or_else(String::new, |part| {
                format!(" with `{CODE}` set to the code in the middle of part {part}")
            });
            return write!(
                f,
                "Refused: {why}, so call `{first}`{of}{with}, do what each part says until it answers that you have read all of them, then make this call again."
            );
        }
        match self.lost {
            Some(Loss::Compacted) => write!(
                f,
                "Refused: your context was compacted, so what `{first}` answered{of} is gone from it."
            )?,
            Some(Loss::Finished) => write!(
                f,
                "Refused: you had finished, so what `{first}` answered{of} before that does not count any more."
            )?,
            None => write!(f, "Refused: you have not called `{first}`{of} yet.")?,
        }
        write!(
            f,
            " Call `{first}`{of}, read all of its answer, then make this call again."
        )?;
        if self.workspace.is_some() {
            write!(f, " Name the workspace the same way in both calls.")?;
        }
        Ok(())
    }
}

/// A call of the first tool that is under way.
#[must_use = "an answer counts only once it is given to `answered`"]
#[derive(Debug)]
pub struct Started {
    agent: String,
    workspace: Option<String>,
    /// The code that came with the answer ([`crate::carried`]).
    code: Option<String>,
    compactions: u64,
    /// When it was made, by the gate's clock.
    at: i64,
    /// The long texts its answer gives whole, and the fixed lists it leaves
    /// out because the answer before it gave them.
    gives: HashSet<Print>,
}

/// The latest answer an agent has for a workspace.
struct Given {
    /// When it was asked for.
    at: i64,
    /// Its place among all the answers the agent was given, from 1 on.
    nth: u64,
    /// The long texts the agent has from it ([`Started::gives`]).
    texts: HashSet<Print>,
}

impl Started {
    /// Takes the code that came with `answer` out of it: this program carries
    /// it, and the agent has nothing to do with it.
    pub fn take_code(&mut self, answer: &mut Value) {
        let Some(answer) = answer.as_object_mut() else {
            return;
        };
        let Some(meta) = answer.get_mut("_meta").and_then(Value::as_object_mut) else {
            return;
        };
        let code = meta.remove(carried::CODE);
        self.code = code.and_then(|code| code.as_str().map(str::to_owned));
        if meta.is_empty() {
            answer.remove("_meta");
        }
    }
}

/// An answer an agent is given in parts.
struct Reading {
    parts: Parts,
    /// What counts once every part has been read.
    call: Option<Started>,
}

/// What one agent has read.
#[derive(Default)]
struct Read {
    /// The workspaces, as the agent named them; none for a call that named none.
    now: HashSet<Option<String>>,
    /// What it had read before its context was compacted or it had finished, and
    /// not again since.
    lost: HashSet<Option<String>>,
    /// Which of the two it was last.
    loss: Loss,
    /// The latest answer for each workspace. A text given before that and
    /// changed since is not among them, though the agent can still see it.
    given: HashMap<Option<String>, Given>,
    /// How many answers it was given.
    answers: u64,
    /// The codes that came with what it has read.
    codes: Arc<Codes>,
    /// The latest answer for each workspace, where it is given in parts.
    parts: HashMap<Option<String>, Reading>,
    /// How often all it had read was lost.
    compactions: u64,
}

impl Read {
    /// `call` was answered, and the agent has the answer. False when its
    /// context was compacted meanwhile.
    fn count(&mut self, call: Started) -> bool {
        if self.compactions != call.compactions {
            return false;
        }
        self.answers += 1;
        let given = Given {
            at: call.at,
            nth: self.answers,
            texts: call.gives,
        };
        self.given.insert(call.workspace.clone(), given);
        self.codes.keep(call.workspace.as_deref(), call.code);
        self.lost.remove(&call.workspace);
        self.now.insert(call.workspace);
        true
    }
}

/// Tells the time, in seconds.
type Clock = Box<dyn Fn() -> i64 + Send + Sync>;

/// What each agent has read, and what is held until it has.
pub struct GroundFirst {
    first: Option<String>,
    before: Vec<String>,
    clock: Clock,
    /// The most bytes in a part, where the first tool's answer is given in
    /// parts.
    part: Option<usize>,
    agents: Mutex<HashMap<String, Read>>,
}

/// A tool's name in one form: servers and harnesses write `a.b` or `a_b`.
fn one_form(tool: &str) -> String {
    tool.replace('.', "_")
}

/// Whether what was read in the workspaces `read` serves a call in `workspace`.
fn covers(read: &HashSet<Option<String>>, workspace: &Option<String>) -> bool {
    match workspace {
        Some(_) => read.contains(workspace),
        None => !read.is_empty(),
    }
}

/// Shows `each` the long texts and lists in `value`, with where they stand,
/// and answers whether it took one out. Names that begin with `_` are left
/// alone: what a server adds to an answer, such as a notice, is always given.
fn each_long(
    value: &mut Value,
    place: &mut Vec<String>,
    each: &mut impl FnMut(&[String], &mut Value) -> bool,
) -> bool {
    match value {
        Value::Object(fields) => {
            let mut taken = false;
            for (name, field) in fields {
                if !name.starts_with('_') {
                    place.push(name.clone());
                    taken |= each_long(field, place, each);
                    place.pop();
                }
            }
            taken
        }
        Value::String(_) | Value::Array(_) if value.to_string().len() >= LONG => each(place, value),
        _ => false,
    }
}

impl GroundFirst {
    /// `first` is the tool that comes first, and `before` names the tools let
    /// through before it. Every agent starts as one that has read nothing.
    pub fn new(first: Option<String>, before: Vec<String>) -> Self {
        Self {
            first,
            before,
            clock: Box::new(crate::oauth::now),
            part: None,
            agents: Mutex::default(),
        }
    }

    /// The same, with another clock than the system's.
    pub fn by_clock(self, clock: impl Fn() -> i64 + Send + Sync + 'static) -> Self {
        Self {
            clock: Box::new(clock),
            ..self
        }
    }

    /// The same, giving the first tool's answer in parts of at most `most`
    /// bytes.
    pub fn in_parts(self, most: usize) -> Self {
        Self {
            part: Some(most),
            ..self
        }
    }

    /// Whether the first tool's answer is given in parts.
    pub fn gives_parts(&self) -> bool {
        self.part.is_some()
    }

    fn agents(&self) -> MutexGuard<'_, HashMap<String, Read>> {
        self.agents.lock().expect("agents lock")
    }

    /// The tool that comes first.
    pub fn first(&self) -> Option<&str> {
        self.first.as_deref()
    }

    /// Whether `tool` is the one that comes first.
    pub fn is_first(&self, tool: &str) -> bool {
        self.first
            .as_deref()
            .is_some_and(|first| one_form(first) == one_form(tool))
    }

    /// Whether `agent` may call `tool` now, in `workspace` where the call
    /// names one. A workspace is let through once the first tool has answered
    /// for that workspace; a call that names none, once it has answered at all.
    pub fn check(&self, agent: &str, tool: &str, workspace: Option<&str>) -> Result<(), Held> {
        let Some(first) = &self.first else {
            return Ok(());
        };
        let tool_form = one_form(tool);
        if self.is_first(tool) || self.before.iter().any(|t| one_form(t) == tool_form) {
            return Ok(());
        }
        let workspace = workspace.map(str::to_owned);
        let agents = self.agents();
        let read = agents.get(agent);
        if read.is_some_and(|r| covers(&r.now, &workspace)) {
            return Ok(());
        }
        let reading = read.and_then(|r| r.parts.get(&workspace));
        let lost = read.filter(|r| covers(&r.lost, &workspace));
        Err(Held {
            first: first.clone(),
            lost: lost.map(|r| r.loss),
            in_parts: self.gives_parts(),
            waits_for: reading.map(|r| r.parts.waits_for()),
            workspace,
        })
    }

    /// Whether `agent` was given an answer of the first tool that it still has.
    pub fn has_read(&self, agent: &str) -> bool {
        let agents = self.agents();
        agents.get(agent).is_some_and(|read| !read.now.is_empty())
    }

    /// The arguments to call the first tool with, so that it answers in full.
    pub fn arguments(arguments: &Value) -> Value {
        let mut kept = arguments.as_object().cloned().unwrap_or_default();
        kept.retain(|name, _| KEPT_ARGUMENTS.contains(&name.as_str()));
        Value::Object(kept)
    }

    /// Describes the first tool as an agent calls it here: with the arguments
    /// that are passed on, the one that asks for everything, and the one that
    /// names the agent's seat.
    pub fn described(tool: &mut Value) {
        let takes = tool.pointer_mut("/inputSchema/properties");
        if let Some(takes) = takes.and_then(Value::as_object_mut) {
            takes.retain(|name, _| KEPT_ARGUMENTS.contains(&name.as_str()));
            let about = "Give me every text whole, also one I was given before. Only when you no longer have it.";
            takes.insert(
                WHOLE.into(),
                json!({"type": "boolean", "description": about}),
            );
            let seat = "The name of the seat you were started on, where you were told one. Give it in your very first call: you keep that seat.";
            takes.insert(SEAT.into(), json!({"type": "string", "description": seat}));
        }
    }

    /// Adds the arguments with which an agent gets an answer part by part.
    pub fn described_in_parts(tool: &mut Value) {
        let takes = tool.pointer_mut("/inputSchema/properties");
        if let Some(takes) = takes.and_then(Value::as_object_mut) {
            let part = "Which part of the answer to give. Leave it out for the first.";
            takes.insert(PART.into(), json!({"type": "integer", "description": part}));
            let code = "The code that stands in the middle of the part you read last.";
            takes.insert(CODE.into(), json!({"type": "string", "description": code}));
        }
    }

    /// What `agent` gets for a call of the first tool with the arguments `sent`
    /// out of an answer it is reading in parts: a part, that it has read them
    /// all, or a refusal. None when the server has to be asked.
    pub fn step(
        &self,
        agent: &str,
        workspace: Option<&str>,
        sent: &Value,
    ) -> Result<Option<String>, String> {
        let first = self.first().unwrap_or_default();
        let part = match &sent[PART] {
            Value::Null => None,
            Value::String(text) if text.trim().is_empty() => None,
            Value::String(text) => Some(text.trim().parse().ok()),
            other => Some(other.as_u64().and_then(|n| usize::try_from(n).ok())),
        };
        let part = match part {
            Some(None) => return Err(format!("Refused: `{PART}` is a number, such as 2.")),
            Some(part) => part,
            None => None,
        };
        let code = sent[CODE].as_str().map(|c| c.trim().to_ascii_uppercase());
        let code = code.filter(|code| !code.is_empty());
        let starts = code.is_none() && part.is_none_or(|part| part == 1);
        if starts && sent[WHOLE] == true {
            return Ok(None);
        }
        let now = (self.clock)();
        let mut agents = self.agents();
        let read = agents.entry(agent.to_string()).or_default();
        let Some(reading) = read.parts.get_mut(&workspace.map(str::to_owned)) else {
            if starts {
                return Ok(None);
            }
            return Err(format!(
                "Refused: there is no part of this answer in your context, so call `{first}` without `{PART}` and `{CODE}` to begin with the first."
            ));
        };
        // Read to its end, or begun too long ago to go on with.
        let is_over = |call: &Started| !is_just_now(call.at, now);
        if starts && part.is_none() && reading.call.as_ref().is_none_or(is_over) {
            return Ok(None);
        }
        let said = reading.parts.step(part, code.as_deref())?;
        if reading.parts.are_read() {
            if let Some(call) = reading.call.take() {
                read.count(call);
            }
        }
        Ok(Some(said))
    }

    /// The first part of `answer`, which the first tool gave to `call`. It
    /// counts once the codes of all its parts came back.
    pub fn first_part(&self, call: Started, answer: &Value) -> Result<String, String> {
        let first = self.first().unwrap_or_default();
        let most = self.part.unwrap_or(in_parts::LIMIT);
        let mut parts = Parts::of(first, &in_parts::text_of(answer), most)
            .map_err(|e| format!("Refused: no random codes can be had here: {e}"))?;
        let mut agents = self.agents();
        let read = agents.entry(call.agent.clone()).or_default();
        if read.compactions != call.compactions {
            return Err(format!(
                "Refused: your context was compacted while `{first}` answered, so call it again."
            ));
        }
        let part = parts.step(None, None)?;
        let workspace = call.workspace.clone();
        let call = Some(call);
        read.parts.insert(workspace, Reading { parts, call });
        Ok(part)
    }

    /// Takes out of the answer to `call` each long text that the answer for
    /// another workspace gave the agent just now, unless it wants the `whole`,
    /// and says so in its place. What was given before the agent last had an
    /// answer for this workspace does not count: whoever calls again gets it
    /// all. Only a [`FIXED`] list is left out whenever the agent was given it.
    /// An answer that is no JSON stays as it is.
    pub fn once(&self, call: &mut Started, answer: &mut Value, whole: bool) {
        let now = (self.clock)();
        let agents = self.agents();
        let read = agents
            .get(&call.agent)
            .filter(|read| !whole && read.compactions == call.compactions);
        let last = read.and_then(|read| read.given.get(&call.workspace));
        let last = last.map_or(0, |given| given.nth);
        let (own, gives) = (&call.workspace, &mut call.gives);
        let mut each = |place: &[String], text: &mut Value| {
            let print: Print = Sha256::digest(json!([place, text]).to_string()).into();
            let is_fixed = text.is_array() && FIXED.iter().any(|fixed| place == *fixed);
            let counts = |given: &Given| {
                let is_new = given.nth > last && is_just_now(given.at, now);
                (is_fixed || is_new) && given.texts.contains(&print)
            };
            let from = read.and_then(|read| read.given.iter().find(|(_, given)| counts(given)));
            let Some((from, _)) = from else {
                gives.insert(print);
                return false;
            };
            if from == own {
                // This answer takes the place of the one that gave it.
                gives.insert(print);
            }
            let when = if is_fixed { "" } else { " minutes ago" };
            let with = match from {
                Some(workspace) => format!("the answer for the workspace `{workspace}`"),
                None => "an earlier answer".into(),
            };
            *text = json!(format!(
                "Unchanged: word for word what you were given with {with}{when}. If you no longer have it, call this again with `{WHOLE}` set to true."
            ));
            true
        };
        if let Some(text) = answer.pointer_mut("/content/0/text") {
            let told = text.as_str().map(serde_json::from_str::<Value>);
            if let Some(Ok(mut told)) = told {
                if each_long(&mut told, &mut Vec::new(), &mut each) {
                    *text = json!(told.to_string());
                }
            }
        }
        if let Some(told) = answer.get_mut("structuredContent") {
            each_long(told, &mut Vec::new(), &mut each);
        }
    }

    /// `agent` calls the first tool in `workspace`.
    pub fn started(&self, agent: &str, workspace: Option<&str>) -> Started {
        Started {
            agent: agent.to_string(),
            workspace: workspace.map(str::to_owned),
            code: None,
            compactions: self.agents().get(agent).map_or(0, |r| r.compactions),
            at: (self.clock)(),
            gives: HashSet::new(),
        }
    }

    /// What goes beside the calls made for `agent`. It keeps up with what the
    /// agent reads, and holds no code after a compaction.
    pub fn carried(&self, agent: &str) -> Carried {
        let mut agents = self.agents();
        let read = agents.entry(agent.to_string()).or_default();
        Carried {
            codes: read.codes.clone(),
            first: self.first.clone(),
        }
    }

    /// The first tool answered `call`, and not with an error. False when the
    /// agent's context was compacted meanwhile: the answer may be gone with
    /// the rest, so it does not count.
    pub fn answered(&self, call: Started) -> bool {
        let mut agents = self.agents();
        agents.entry(call.agent.clone()).or_default().count(call)
    }

    /// The context of `agent` was compacted: it has read nothing any more.
    pub fn compacted(&self, agent: &str) {
        self.lose(agent, Loss::Compacted);
    }

    /// `agent` has finished. If it goes on, it reads again: its session with the
    /// server has ended, and what is asked of it may have changed since.
    pub fn finished(&self, agent: &str) {
        self.lose(agent, Loss::Finished);
    }

    fn lose(&self, agent: &str, loss: Loss) {
        let mut agents = self.agents();
        let read = agents.entry(agent.to_string()).or_default();
        read.loss = loss;
        read.compactions += 1;
        read.given.clear();
        read.parts.clear();
        read.codes.forget();
        let gone = std::mem::take(&mut read.now);
        read.lost.extend(gone);
    }
}
