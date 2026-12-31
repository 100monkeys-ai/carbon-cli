//! Which agent of a harness made a tool call (Carbon Forge ADR-0249 D2).
//!
//! A harness starts one local program for all its agents, so a call does not
//! say who made it. The harness gives every call an id, and runs a hook before
//! it that knows the agent. The hook names the agent as the owner of the id;
//! the call brings the id along, and its owner is looked up here.
//!
//! The name comes from nowhere else: what an agent writes into a call is never
//! read as a name. Where the owner is not certain the call is refused, and
//! nothing here guesses.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::{Mutex, MutexGuard};
use std::time::Duration;

use serde_json::{Value, json};
use tokio::sync::Notify;
use tokio::time::Instant;

/// How long a call waits for the hook to name its owner. The hook ends before
/// the call starts, so as a rule there is nothing to wait for.
pub const WAIT: Duration = Duration::from_secs(1);

/// How many named calls may be waiting to be made. A call can wait long for a
/// person's yes; past this many, the one named first is forgotten, and refused.
const MOST_WAITING: usize = 256;

/// An agent of the harness.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Agent {
    /// The harness's own session. It changes when a person clears the context.
    pub session: String,
    /// The harness's id of a helper agent; none for the main agent.
    pub id: Option<String>,
    /// The agent's type, where the harness gives one.
    pub kind: Option<String>,
}

impl Agent {
    /// The agent a hook's message names: `session`, the harness's session;
    /// `agent` and `kind`, empty text for the main agent.
    pub fn reported(message: &Value) -> Result<Self, Refusal> {
        Ok(Self {
            session: filled(message, "session")?.ok_or(Refusal::HookSaidTooLittle)?,
            id: filled(message, "agent")?,
            kind: filled(message, "kind")?,
        })
    }
}

/// Why a call, or the naming of its owner, is refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum Refusal {
    #[error("Refused: only the plugin's own hook makes this call.")]
    NotTheHook,
    #[error(
        "Refused: the plugin's hook did not say which call it is for, which agent made it, or what the call held."
    )]
    HookSaidTooLittle,
    #[error(
        "Refused: this call came without an id, so nobody can say which agent made it. Is the plugin that names the caller installed and switched on?"
    )]
    NoId,
    #[error(
        "Refused: the hook names the caller by the call's id, and the harness sent no id with the call. This version of the harness may no longer send one."
    )]
    IdNoLongerSent,
    #[error(
        "Refused: no hook said which agent made this call. If this agent started before the plugin was switched on, start a new agent, or use the command line. Otherwise see whether the plugin is switched on."
    )]
    NotNamed,
    #[error("Refused: this call was named twice, and not alike.")]
    NamedTwice,
    #[error("Refused: the id of this call was used before.")]
    UsedBefore,
    #[error(
        "Refused: what the harness says about this call does not fit the agent the hook named for it, so nobody can say which agent made it. This version of the harness may not be supported."
    )]
    NotConfirmed,
    #[error("Refused: another plugin changed this call after the agent made it.")]
    Changed,
    #[error(
        "Refused: a helper agent started and the harness did not say which, so helpers cannot be told from the main agent. This version of the harness is not supported."
    )]
    HelperNotNamed,
}

/// What the hook said about a call that has not come yet.
struct Named {
    agent: Agent,
    input: Value,
    /// It was named again with another agent or another input.
    torn: bool,
}

#[derive(Default)]
struct State {
    named: HashMap<String, Named>,
    /// The ids in `named`, the oldest first.
    order: VecDeque<String>,
    used: HashSet<String>,
    /// A hook has named an owner in this run.
    hook_ran: bool,
    /// A helper agent started and the harness gave no id for it.
    helper_not_named: bool,
}

/// The owners of the calls of one harness session.
pub struct CallOwners {
    state: Mutex<State>,
    news: Notify,
    wait: Duration,
}

impl CallOwners {
    /// `wait`: how long a call waits for its owner; [`WAIT`] outside tests.
    pub fn new(wait: Duration) -> Self {
        Self {
            state: Mutex::new(State::default()),
            news: Notify::new(),
            wait,
        }
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().expect("owners lock")
    }

    /// The hook's message: `id`, the call's id; `session`, the harness's
    /// session; `agent` and `kind`, empty text for the main agent; `input`,
    /// what the agent wrote into the call. A message without one of them
    /// names nobody.
    ///
    /// `call_id` is the id this message itself came with. A hook's has none.
    /// An agent's has one, so an agent cannot name an owner.
    pub fn name(&self, message: &Value, call_id: Option<&str>) -> Result<(), Refusal> {
        if call_id.is_some() {
            return Err(Refusal::NotTheHook);
        }
        let id = filled(message, "id")?.ok_or(Refusal::HookSaidTooLittle)?;
        let agent = Agent::reported(message)?;
        let input = input_of(message.get("input")).ok_or(Refusal::HookSaidTooLittle)?;

        let mut state = self.state();
        state.hook_ran = true;
        if state.used.contains(&id) {
            return Err(Refusal::UsedBefore);
        }
        if let Some(before) = state.named.get_mut(&id) {
            // A harness may run a hook twice for one call; it then says the same.
            before.torn |= before.agent != agent || before.input != input;
            return if before.torn {
                Err(Refusal::NamedTwice)
            } else {
                Ok(())
            };
        }
        let named = Named {
            agent,
            input,
            torn: false,
        };
        state.order.push_back(id.clone());
        state.named.insert(id, named);
        if state.order.len() > MOST_WAITING {
            if let Some(oldest) = state.order.pop_front() {
                state.named.remove(&oldest);
            }
        }
        drop(state);
        self.news.notify_waiters();
        Ok(())
    }

    /// The hook's message when a helper agent starts, with its id as `agent`.
    ///
    /// A harness fills in empty text for a field it does not have, and empty
    /// text also means the main agent. If it ever renamed the helper's id,
    /// each helper would pass for the main agent, with its rights. A helper
    /// that starts without an id shows that, and from then on every call is
    /// refused.
    pub fn helper_started(&self, message: &Value, call_id: Option<&str>) -> Result<(), Refusal> {
        if call_id.is_some() {
            return Err(Refusal::NotTheHook);
        }
        if matches!(filled(message, "agent"), Ok(Some(_))) {
            return Ok(());
        }
        self.state().helper_not_named = true;
        Err(Refusal::HelperNotNamed)
    }

    /// The agent that made the call `call_id`, which brought `arguments`.
    /// Answers once for an id: whatever the answer, the id is used up.
    pub async fn owner(&self, call_id: Option<&str>, arguments: &Value) -> Result<Agent, Refusal> {
        let Some(id) = call_id.filter(|id| !id.is_empty()) else {
            return Err(if self.state().hook_ran {
                Refusal::IdNoLongerSent
            } else {
                Refusal::NoId
            });
        };
        let until = Instant::now() + self.wait;
        loop {
            let news = self.news.notified();
            tokio::pin!(news);
            // Listen before looking, so a name given in between is not missed.
            news.as_mut().enable();
            if let Some(answer) = self.take(id, arguments) {
                return answer;
            }
            if tokio::time::timeout_at(until, news).await.is_err() {
                // The last look also uses the id up: a name that comes later is too late.
                return self.take(id, arguments).unwrap_or_else(|| {
                    self.state().used.insert(id.to_string());
                    Err(Refusal::NotNamed)
                });
            }
        }
    }

    /// The answer for a call that is named or used; none while it is neither.
    fn take(&self, id: &str, arguments: &Value) -> Option<Result<Agent, Refusal>> {
        let mut state = self.state();
        if state.used.contains(id) {
            return Some(Err(Refusal::UsedBefore));
        }
        let named = state.named.remove(id)?;
        state.order.retain(|other| other != id);
        state.used.insert(id.to_string());
        Some(if state.helper_not_named {
            Err(Refusal::HelperNotNamed)
        } else if named.torn {
            Err(Refusal::NamedTwice)
        } else if input_of(Some(arguments)).as_ref() != Some(&named.input) {
            Err(Refusal::Changed)
        } else {
            Ok(named.agent)
        })
    }
}

/// A text the hook sent under `key`: none when it is empty. One that is
/// missing, or a placeholder the harness did not fill in, is refused.
fn filled(message: &Value, key: &str) -> Result<Option<String>, Refusal> {
    match message.get(key) {
        Some(Value::String(text)) if text.is_empty() => Ok(None),
        Some(Value::String(text)) if !text.contains("${") => Ok(Some(text.clone())),
        _ => Err(Refusal::HookSaidTooLittle),
    }
}

/// A call's input as an object: as it is, or from JSON text, as a hook sends
/// it. No input is an empty one. None for anything else.
pub(crate) fn input_of(value: Option<&Value>) -> Option<Value> {
    match value? {
        Value::Null => Some(json!({})),
        Value::String(text) => serde_json::from_str(text).ok().filter(Value::is_object),
        object @ Value::Object(_) => Some(object.clone()),
        _ => None,
    }
}
