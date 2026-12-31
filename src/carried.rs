//! The code a server may answer with its grounding, and ask for on each later
//! call (Carbon Forge ADR-0249 D3). A program that carries it for an agent says
//! so when it asks for the grounding; the code then travels beside the calls, in
//! their `_meta`, and the agent sees nothing of it.
//!
//! It belongs to one agent and one workspace, is held in memory only, and is
//! forgotten with the text it came with ([`crate::ground_first`]). On the
//! command line it is the caller's to give, on each command.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard};

use serde_json::{Value, json};

/// Where the code stands, in the `_meta` of an answer and of a call.
pub const CODE: &str = "grounding_code";

/// What tells the server that this program carries the code for its agent.
const CARRIES: &str = "carries_grounding_code";

/// The codes of one agent, by the workspace as it was named; none for one that
/// goes with every call.
#[derive(Default)]
pub(crate) struct Codes(Mutex<HashMap<Option<String>, String>>);

impl Codes {
    fn held(&self) -> MutexGuard<'_, HashMap<Option<String>, String>> {
        self.0.lock().expect("codes lock")
    }

    /// `code` came with the latest answer for `workspace`; none came for `None`.
    pub(crate) fn keep(&self, workspace: Option<&str>, code: Option<String>) {
        let workspace = workspace.map(|w| w.trim().to_string());
        let mut held = self.held();
        match code {
            Some(code) => held.insert(workspace, code),
            None => held.remove(&workspace),
        };
    }

    pub(crate) fn forget(&self) {
        self.held().clear();
    }

    /// The code for a call with these arguments. One that names no workspace
    /// acts in none, and any of the agent's codes serves it.
    fn of(&self, arguments: &Value) -> Option<String> {
        let named = arguments["workspace"].as_str().map(str::trim);
        let held = self.held();
        let code = match named.filter(|w| !w.is_empty()) {
            Some(workspace) => held
                .get(&Some(workspace.to_string()))
                .or_else(|| held.get(&None)),
            None => held.values().next(),
        };
        code.cloned()
    }
}

/// What a client puts beside the calls it makes for one agent.
#[derive(Clone, Default)]
pub struct Carried {
    pub(crate) codes: Arc<Codes>,
    /// The tool that answers the code.
    pub(crate) first: Option<String>,
}

impl Carried {
    /// The one code a caller gave for all calls of its command.
    pub fn given(code: &str) -> Self {
        let carried = Self::default();
        carried.codes.keep(None, Some(code.to_string()));
        carried
    }

    /// What goes into the `_meta` of `call`, a tool's name and its arguments.
    pub fn beside(&self, call: &Value) -> Vec<(&'static str, Value)> {
        // Servers and harnesses write `a.b` or `a_b`.
        let one_form = |tool: &str| tool.replace('.', "_");
        let tool = one_form(call["name"].as_str().unwrap_or_default());
        let is_first = self.first.as_deref().is_some_and(|f| one_form(f) == tool);
        let mut beside = Vec::new();
        if is_first {
            beside.push((CARRIES, json!(true)));
        }
        if let Some(code) = self.codes.of(&call["arguments"]) {
            beside.push((CODE, json!(code)));
        }
        beside
    }
}
