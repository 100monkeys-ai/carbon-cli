//! What an agent must do first (Carbon Forge ADR-0249 D3). A server may ask
//! an agent to read a workspace's grounding before it does anything else. An
//! agent that starts, or whose context was compacted, has not read it, and
//! only the program between the agent and the server can know that.
//!
//! The tool that comes first is named by whoever starts this program, as are
//! the few tools that are let through before it. Without one, nothing is held.
//!
//! Much of what that tool answers is the same in every workspace. An agent is
//! given each long text once, and all of them again after a compaction. This
//! program goes by what it has given the agent, never by what the agent says.
//!
//! This keeps the agent's session with the server, and all it holds there. It
//! is no rule of the server: another connection is not held by it.

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::sync::{Mutex, MutexGuard};

use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};

/// The arguments the first tool is called with. Any other could ask for less
/// than the whole text, such as one naming the version the agent has already
/// read, and lost.
const KEPT_ARGUMENTS: [&str; 2] = ["workspace", "instance"];

/// The argument with which an agent asks for all of the texts again.
pub const WHOLE: &str = "whole";

/// A text or a list shorter than this many bytes is always given.
const LONG: usize = 1000;

/// Tells a text from every other, and from the same one in another place.
type Print = [u8; 32];

/// Why a call is held: what the agent has to do before it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Held {
    first: String,
    workspace: Option<String>,
    compacted: bool,
}

impl fmt::Display for Held {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let first = &self.first;
        let of = match &self.workspace {
            Some(workspace) => format!(" for the workspace {workspace}"),
            None => String::new(),
        };
        if self.compacted {
            write!(
                f,
                "Refused: your context was compacted, so what `{first}` answered{of} is gone from it."
            )?;
        } else {
            write!(f, "Refused: you have not called `{first}`{of} yet.")?;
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
    compactions: u64,
    /// The long texts the agent has from this workspace once it is answered.
    has: HashSet<Print>,
}

/// What one agent has read.
#[derive(Default)]
struct Read {
    /// The workspaces, as the agent named them; none for a call that named none.
    now: HashSet<Option<String>>,
    /// What it had read before its context was compacted, and not again since.
    lost: HashSet<Option<String>>,
    /// The long texts in its context that still hold: those of the latest
    /// answer for each workspace. One given before that and changed since is
    /// not among them, though the agent can still see it.
    texts: HashMap<Option<String>, HashSet<Print>>,
    compactions: u64,
}

/// What each agent has read, and what is held until it has.
pub struct GroundFirst {
    first: Option<String>,
    before: Vec<String>,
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
            agents: Mutex::default(),
        }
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
        Err(Held {
            first: first.clone(),
            compacted: read.is_some_and(|r| covers(&r.lost, &workspace)),
            workspace,
        })
    }

    /// The arguments to call the first tool with, so that it answers in full.
    pub fn arguments(arguments: &Value) -> Value {
        let mut kept = arguments.as_object().cloned().unwrap_or_default();
        kept.retain(|name, _| KEPT_ARGUMENTS.contains(&name.as_str()));
        Value::Object(kept)
    }

    /// Describes the first tool as an agent calls it here: with the arguments
    /// that are passed on, and the one that asks for everything.
    pub fn described(tool: &mut Value) {
        let takes = tool.pointer_mut("/inputSchema/properties");
        if let Some(takes) = takes.and_then(Value::as_object_mut) {
            takes.retain(|name, _| KEPT_ARGUMENTS.contains(&name.as_str()));
            let about = "Give me every text whole, also one I was given before. Only when you no longer have it: after a compaction you get all of them by yourself.";
            takes.insert(
                WHOLE.into(),
                json!({"type": "boolean", "description": about}),
            );
        }
    }

    /// Takes out of the answer to `call` each long text the agent has in its
    /// context, unless it wants the `whole`, and says so in its place. An
    /// answer that is no JSON stays as it is.
    pub fn once(&self, call: &mut Started, answer: &mut Value, whole: bool) {
        let agents = self.agents();
        let has = agents
            .get(&call.agent)
            .filter(|read| !whole && read.compactions == call.compactions)
            .map(|read| &read.texts);
        let (from, now_has) = (&call.workspace, &mut call.has);
        let mut each = |place: &[String], text: &mut Value| {
            let print: Print = Sha256::digest(json!([place, text]).to_string()).into();
            let holds = |of: &&Option<String>| has.is_some_and(|has| has[*of].contains(&print));
            let own = has.and_then(|has| has.get_key_value(from));
            let own = own.map(|(of, _)| of).filter(holds);
            let given = own.or_else(|| has?.keys().find(holds));
            if given.is_none() || own.is_some() {
                now_has.insert(print);
            }
            let Some(given) = given else {
                return false;
            };
            let with = match given {
                Some(workspace) => format!("the answer for the workspace `{workspace}`"),
                None => "an earlier answer".into(),
            };
            *text = json!(format!(
                "Unchanged: word for word what you were given with {with}, and your context was not compacted since. If you no longer have it, call this again with `{WHOLE}` set to true."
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
            compactions: self.agents().get(agent).map_or(0, |r| r.compactions),
            has: HashSet::new(),
        }
    }

    /// The first tool answered `call`, and not with an error. False when the
    /// agent's context was compacted meanwhile: the answer may be gone with
    /// the rest, so it does not count.
    pub fn answered(&self, call: Started) -> bool {
        let mut agents = self.agents();
        let read = agents.entry(call.agent).or_default();
        if read.compactions != call.compactions {
            return false;
        }
        read.texts.insert(call.workspace.clone(), call.has);
        read.lost.remove(&call.workspace);
        read.now.insert(call.workspace);
        true
    }

    /// The context of `agent` was compacted: it has read nothing any more.
    pub fn compacted(&self, agent: &str) {
        let mut agents = self.agents();
        let read = agents.entry(agent.to_string()).or_default();
        read.compactions += 1;
        read.texts.clear();
        let gone = std::mem::take(&mut read.now);
        read.lost.extend(gone);
    }
}
