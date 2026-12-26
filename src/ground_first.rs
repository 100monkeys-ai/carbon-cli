//! What an agent must do first (Carbon Forge ADR-0249 D3). A server may ask
//! an agent to read a workspace's grounding before it does anything else. An
//! agent that starts, or whose context was compacted, has not read it, and
//! only the program between the agent and the server can know that.
//!
//! The tool that comes first is named by whoever starts this program, as are
//! the few tools that are let through before it. Without one, nothing is held.
//!
//! This keeps the agent's session with the server, and all it holds there. It
//! is no rule of the server: another connection is not held by it.

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::sync::{Mutex, MutexGuard};

use serde_json::Value;

/// The arguments the first tool is called with. Any other could ask for less
/// than the whole text, such as one naming the version the agent has already
/// read, and lost.
const KEPT_ARGUMENTS: [&str; 2] = ["workspace", "instance"];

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
}

/// What one agent has read.
#[derive(Default)]
struct Read {
    /// The workspaces, as the agent named them; none for a call that named none.
    now: HashSet<Option<String>>,
    /// What it had read before its context was compacted, and not again since.
    lost: HashSet<Option<String>>,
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

    /// `agent` calls the first tool in `workspace`.
    pub fn started(&self, agent: &str, workspace: Option<&str>) -> Started {
        Started {
            agent: agent.to_string(),
            workspace: workspace.map(str::to_owned),
            compactions: self.agents().get(agent).map_or(0, |r| r.compactions),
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
        read.lost.remove(&call.workspace);
        read.now.insert(call.workspace);
        true
    }

    /// The context of `agent` was compacted: it has read nothing any more.
    pub fn compacted(&self, agent: &str) {
        let mut agents = self.agents();
        let read = agents.entry(agent.to_string()).or_default();
        read.compactions += 1;
        let gone = std::mem::take(&mut read.now);
        read.lost.extend(gone);
    }
}
