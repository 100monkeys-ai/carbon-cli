//! Helpers that work from items (Carbon Forge ADR-0249, clause 17). Where a
//! person has switched that on, a helper gets its work from the record and not
//! from the agent that starts it: it starts with one fixed text that names its
//! seat and its item, and is written to with one fixed message.
//!
//! A second setting, apart from the first, says whether a helper may write in
//! its own words to the agent that started it.
//!
//! Here is what those texts are and what is known of each helper. The hooks
//! that ask, and the calls to the server, are in [`crate::agents`]; which
//! helper works from which start is in [`crate::starts`]. Both settings, the texts and the names of the server's tools come from whoever
//! starts this program, and hold as long as it runs.

use std::cell::RefCell;
use std::collections::HashMap;
use std::fmt;

use anyhow::{Result, anyhow, bail};
use serde_json::{Value, json};

use crate::mcp::McpError;
use crate::starts::{Checked, Starts};

/// What only the harness's hooks call: whether a start, a message or a workflow
/// goes through.
pub const CHECK: &str = "check_order";

/// The argument with which a helper names its item.
pub const ITEM: &str = "item";

/// The main agent, as the harness's tool for messages names it.
const MAIN: &str = "main";

/// What stands in a start's text for the name of the seat, and for the item.
const SEAT_BLANK: &str = "<seat>";
const ITEM_BLANK: &str = "<item>";

/// An item, by its workspace and its key there.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Item {
    pub workspace: String,
    pub key: String,
}

impl Item {
    /// The item written `workspace/ITEM-1`; none for anything else.
    pub fn named(text: &str) -> Option<Self> {
        let (workspace, key) = text.split_once('/')?;
        let number = key.strip_prefix("ITEM-")?;
        let is_number = !number.is_empty() && number.chars().all(|c| c.is_ascii_digit());
        (is_name(workspace) && is_number).then(|| Self {
            workspace: workspace.to_string(),
            key: key.to_string(),
        })
    }

    /// The item as a session's brief. The server takes the workspace only where
    /// it is another than the seat's own.
    pub fn brief(&self, is_elsewhere: bool) -> Value {
        let mut brief = json!({"target_kind": "record", "target": self.key});
        if is_elsewhere {
            brief["target_workspace"] = json!({"workspace": self.workspace});
        }
        brief
    }
}

impl fmt::Display for Item {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}/{}", self.workspace, self.key)
    }
}

/// What a start names: the helper's type, its seat and, for a type that has
/// one, its item.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Work {
    pub kind: String,
    pub seat: String,
    pub item: Option<Item>,
}

/// Whether the server refused a brief because the workspace it names is the
/// seat's own.
pub fn is_own_workspace(e: &anyhow::Error) -> bool {
    e.downcast_ref::<McpError>()
        .is_some_and(|e| e.refuses_arguments() && e.to_string().contains("target_workspace"))
}

/// Whether `text` can be the name of a seat or of a workspace. No text that
/// tells an agent something is one.
fn is_name(text: &str) -> bool {
    let is_of_one = |c: char| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.');
    !text.is_empty() && text.len() <= 64 && text.chars().all(is_of_one)
}

/// The letters and digits of a type's name. A harness may take a name also
/// where the rest of it is written another way.
fn letters(name: &str) -> String {
    let kept = name.chars().filter(|c| c.is_alphanumeric());
    kept.flat_map(char::to_lowercase).collect()
}

/// Whether a field of a call holds nothing that tells an agent something.
fn says_nothing(value: &Value) -> bool {
    value.is_null() || value.is_boolean() || value.is_number() || value == ""
}

/// What stands before the first blank in `text`, the blank, and what follows.
fn next_blank(text: &str) -> Option<(&str, &'static str, &str)> {
    [SEAT_BLANK, ITEM_BLANK]
        .into_iter()
        .filter_map(|blank| {
            let (before, after) = text.split_once(blank)?;
            Some((before, blank, after))
        })
        .min_by_key(|(before, _, _)| before.len())
}

/// A type of helper, and the one text it starts with.
#[derive(Debug, Clone)]
struct Start {
    kind: String,
    text: String,
}

impl Start {
    /// From `type=text`.
    fn of(raw: &str) -> Result<Self> {
        let start = raw.split_once('=').map(|(kind, text)| Self {
            kind: kind.trim().to_string(),
            text: text.to_string(),
        });
        let count = |blank: &str| {
            let text = start.as_ref().map_or("", |s| s.text.as_str());
            text.matches(blank).count()
        };
        let is_good = count(SEAT_BLANK) == 1 && count(ITEM_BLANK) <= 1;
        start
            .filter(|s| is_good && !s.kind.is_empty())
            .ok_or_else(|| {
                anyhow!(
                    "--start is a helper's type and its text, as `type=text`, with `{SEAT_BLANK}` once in the text and `{ITEM_BLANK}` at most once, not `{raw}`"
                )
            })
    }

    /// Whether a helper of this type has an item.
    fn has_item(&self) -> bool {
        self.text.contains(ITEM_BLANK)
    }

    /// Whether a harness that is told to start `kind` starts this type. A
    /// plugin's type is also known by its name without the plugin's. A person's
    /// own type of that short name can't be told from it, so it is held too.
    fn is_meant_by(&self, kind: &str) -> bool {
        let short = self.kind.rsplit(':').next().unwrap_or_default();
        let meant = letters(kind);
        !meant.is_empty() && [self.kind.as_str(), short].map(letters).contains(&meant)
    }

    /// The seat and the item in `said`, where it is this text and nothing else.
    fn read(&self, said: &str) -> Option<(String, Option<Item>)> {
        let (mut seat, mut item) = (None, None);
        let (mut text, mut said) = (self.text.as_str(), said);
        while let Some((before, blank, after)) = next_blank(text) {
            said = said.strip_prefix(before)?;
            let is_of_one = |c: char| c.is_ascii_alphanumeric() || "-_./".contains(c);
            let end = said.find(|c: char| !is_of_one(c)).unwrap_or(said.len());
            let (filled, rest) = said.split_at(end);
            if blank == SEAT_BLANK {
                seat = Some(filled).filter(|name| is_name(name));
            } else {
                item = Some(Item::named(filled)?);
            }
            (text, said) = (after, rest);
        }
        (text == said).then_some((seat?.to_string(), item))
    }
}

/// The texts helpers start with and are written to with, the server's tools
/// this needs, and what is known of the helpers.
#[derive(Debug, Clone)]
pub struct Orders {
    starts: Vec<Start>,
    message: String,
    /// The server's tool that reads a seat.
    pub seats: String,
    /// The one that reads an item.
    pub item: String,
    /// The one that sets a session's brief.
    pub brief: String,
    /// Whether helpers work only from items.
    pub holds: bool,
    /// Whether a helper may write to the agent that started it.
    lets_up: bool,
    /// How a message names the agent that started each helper, by the
    /// harness's ids; none where two were reported. It is kept as long as this
    /// program runs: a helper that has ended can be woken.
    parents: RefCell<HashMap<String, Option<String>>>,
    /// The starts that were checked, and who works from them.
    checked: RefCell<Starts>,
}

impl Orders {
    /// None without a start: then nothing is held.
    pub fn new(
        starts: Vec<String>,
        message: Option<String>,
        seats: Option<String>,
        item: Option<String>,
        brief: Option<String>,
        holds: bool,
        lets_up: bool,
    ) -> Result<Option<Self>> {
        let starts = starts.iter().filter(|s| !s.trim().is_empty());
        let starts = starts.map(|s| Start::of(s)).collect::<Result<Vec<_>>>()?;
        if starts.is_empty() {
            return Ok(None);
        }
        let (Some(message), Some(seats), Some(item), Some(brief)) = (message, seats, item, brief)
        else {
            bail!("--start goes with --message, --seats, --item and --brief");
        };
        Ok(Some(Self {
            starts,
            message,
            seats,
            item,
            brief,
            holds,
            lets_up,
            parents: RefCell::default(),
            checked: RefCell::default(),
        }))
    }

    /// The agent `by`, none for the main agent, started `helper`. Where two
    /// agents are reported, nobody can say which it was, and that stays so.
    pub fn started(&self, helper: &str, by: Option<String>) {
        if by.as_deref() == Some(helper) {
            return;
        }
        let by = Some(by.unwrap_or_else(|| MAIN.to_string()));
        let mut parents = self.parents.borrow_mut();
        let known = parents
            .entry(helper.to_string())
            .or_insert_with(|| by.clone());
        if *known != by {
            *known = None;
        }
    }

    /// How a message names the agent that started `helper`; none where that is
    /// not known.
    fn parent(&self, helper: &str) -> Option<String> {
        self.parents.borrow().get(helper).cloned().flatten()
    }

    /// The same, where a helper may write to it.
    pub fn way_up(&self, helper: &str) -> Option<String> {
        self.parent(helper).filter(|_| self.lets_up)
    }

    /// Whether `to` names one agent for certain: the main agent, or one by its
    /// id. Anything else may be a name, and nobody here can say whose.
    fn is_certain(&self, to: &str) -> bool {
        let parents = self.parents.borrow();
        let is_parent = || parents.values().any(|p| p.as_deref() == Some(to));
        to == MAIN || parents.contains_key(to) || is_parent()
    }

    /// Whether a helper of the type `kind` has an item; none for a type that
    /// gets no answer.
    pub fn has_item(&self, kind: Option<&str>) -> Option<bool> {
        let start = self.starts.iter().find(|s| Some(s.kind.as_str()) == kind)?;
        Some(start.has_item())
    }

    /// The types that get an answer, for a refusal.
    pub fn kinds(&self) -> String {
        let kinds: Vec<String> = self
            .starts
            .iter()
            .map(|s| format!("`{}`", s.kind))
            .collect();
        kinds.join(" and ")
    }

    /// Refuses a start that would pass for a message. One is a start that goes
    /// on with a helper that ran before: its text would reach that one. The
    /// other gives a helper of any type the name of the main agent or another
    /// agent's id: what is written to that helper would seem to go to that
    /// agent. Where neither setting holds a message there is nothing to pass
    /// for.
    pub fn check_new(&self, input: &Value) -> Result<()> {
        if !self.holds && self.lets_up {
            return Ok(());
        }
        if !says_nothing(&input["resume"]) {
            bail!(
                "Refused: a start begins a new helper here, so leave `resume` out. A helper that ran before goes on when it is sent this message, unless its start is over; then start a new one: {}",
                self.message
            );
        }
        let name = input["name"].as_str().unwrap_or_default().trim();
        if name.eq_ignore_ascii_case(MAIN) || self.is_certain(name) {
            bail!(
                "Refused: `{name}` is how messages reach another agent, so no helper can have it as its name. Leave `name` out."
            );
        }
        Ok(())
    }

    /// What a start names; none for a helper of another type, which starts
    /// with any text and gets no answer here.
    pub fn start(&self, input: &Value) -> Result<Option<Work>> {
        let kind = input["subagent_type"].as_str().unwrap_or_default();
        let Some(start) = self.starts.iter().find(|s| s.is_meant_by(kind)) else {
            return Ok(None);
        };
        let said = input["prompt"].as_str().unwrap_or_default();
        let Some((seat, item)) = start.read(said) else {
            let item = if start.has_item() {
                format!(" and `{ITEM_BLANK}` its item, as `workspace/ITEM-1`")
            } else {
                String::new()
            };
            bail!(
                "Refused: a helper of the type `{}` starts only with this text, word for word: {}\nIn it, `{SEAT_BLANK}` is the name of its seat{item}. What else it has to know goes on the record: on its item, or in a notice.",
                start.kind,
                start.text
            );
        };
        let work = Work {
            kind: start.kind.clone(),
            seat,
            item,
        };
        work.check_fields(input)?;
        Ok(Some(work))
    }

    /// Refuses a message of `by`, none for the main agent, that is neither the
    /// fixed one nor allowed by a setting. What a helper writes to the agent
    /// that started it goes by the one setting, every other message by the
    /// other.
    pub fn check_message(&self, by: Option<&str>, input: &Value) -> Result<()> {
        let Err(refused) = self.check_fixed(input) else {
            return Ok(());
        };
        let to = input["to"].as_str().unwrap_or_default();
        let parent = by.and_then(|by| self.parent(by));
        if let Some(parent) = &parent {
            let is_up = to == parent;
            // Own words are a text; the harness has messages of other forms.
            if is_up && self.lets_up && (!self.holds || input["message"].is_string()) {
                return Ok(());
            }
            if !self.lets_up && is_up {
                bail!(
                    "Refused: no helper writes to the agent that started it here. What you have to say goes on the record: on your item, or in a notice."
                );
            }
            if !self.lets_up && !self.is_certain(to) {
                bail!(
                    "Refused: no helper writes to the agent that started it here, and nobody can say whether `{to}` is that one. Give the id of the agent you mean as `to`, not a name. What is for the agent that started you goes on the record: on your item, or in a notice."
                );
            }
        }
        if !self.holds {
            return Ok(());
        }
        match parent {
            Some(parent) if self.lets_up => bail!(
                "{refused:#}\nIn your own words, as a text, you write to the agent that started you: give `{parent}` as `to`."
            ),
            None if by.is_some() => bail!(
                "{refused:#}\nIt is not known which agent started you, so you can't write to it in your own words either. What you say last goes to it when you end."
            ),
            _ => Err(refused),
        }
    }

    /// Refuses any message but the fixed one. Whatever else the call holds as
    /// text beside the name of the one it is for has to be that message too.
    fn check_fixed(&self, input: &Value) -> Result<()> {
        let is_fixed = |value: &Value| value.as_str() == Some(self.message.as_str());
        let is_good = is_fixed(&input["message"])
            && input.as_object().is_some_and(|fields| {
                fields
                    .iter()
                    .all(|(name, v)| name == "to" || is_fixed(v) || says_nothing(v))
            });
        if is_good {
            return Ok(());
        }
        bail!(
            "Refused: an agent is sent only this message, word for word, and as its summary the same or none: {}\nWhat you have to say goes on the record: on the item it is about, or in a notice.",
            self.message
        )
    }

    /// [`Starts::begin`].
    pub fn begin(&self, call: String, work: Work, by: String) {
        self.checked.borrow_mut().begin(call, work, by);
    }

    /// The harness runs `agent`, a helper of the type `kind`:
    /// [`Starts::appears`].
    pub fn appears(&self, agent: String, kind: Option<&str>) {
        let meant = kind.and_then(|kind| {
            let start = self.starts.iter().find(|s| s.is_meant_by(kind))?;
            Some((start.kind.as_str(), start.kind == kind))
        });
        self.checked.borrow_mut().appears(agent, meant);
    }

    /// [`Starts::ran`].
    pub fn ran(&self, call: &str, helper: Option<&str>) {
        self.checked.borrow_mut().ran(call, helper);
    }

    /// [`Starts::fails`].
    pub fn fails(&self, call: &str) {
        self.checked.borrow_mut().fails(call);
    }

    /// [`Starts::turn_ends`].
    pub fn turn_ends(&self, by: &str) {
        self.checked.borrow_mut().turn_ends(by);
    }

    /// [`Starts::turns_of`].
    pub fn turns_of(&self, by: &str) -> u64 {
        self.checked.borrow().turns_of(by)
    }

    /// [`Starts::take`].
    pub fn take(&self, agent: &str, work: &Work) -> Option<Checked> {
        self.checked.borrow_mut().take(agent, work)
    }

    /// [`Starts::give_back`].
    pub fn give_back(&self, agent: &str) {
        self.checked.borrow_mut().give_back(agent);
    }

    /// [`Starts::works_from_one`].
    pub fn works_from_one(&self, agent: &str) -> bool {
        self.checked.borrow().works_from_one(agent)
    }

    /// [`Starts::work_of`].
    pub fn work_of(&self, agent: &str) -> Option<Result<Option<Item>, String>> {
        self.checked.borrow().work_of(agent)
    }

    /// [`Starts::give`].
    pub fn give(&self, agent: String, work: Result<Option<Item>, String>) {
        self.checked.borrow_mut().give(agent, work);
    }
}

impl Work {
    /// Refuses a start whose other fields say something of their own: the
    /// helper, or who watches it, may read them like its text.
    fn check_fields(&self, input: &Value) -> Result<()> {
        let item = self.item.as_ref().map(ToString::to_string);
        let is_good = |name: &str, value: &Value| match (name, value.as_str()) {
            ("subagent_type" | "prompt", _) => true,
            ("name", Some(said)) => said.is_empty() || said == self.seat,
            ("description", Some(said)) => {
                said.is_empty() || said == self.seat || Some(said) == item.as_deref()
            }
            ("model", Some(said)) => said.is_empty() || is_name(said),
            _ => says_nothing(value),
        };
        let mut fields = input.as_object().into_iter().flatten();
        let Some((name, _)) = fields.find(|(name, value)| !is_good(name, value)) else {
            return Ok(());
        };
        bail!(
            "Refused: `{name}` says something that does not belong in a start. Beside the text, `description` is the helper's seat or its item, `name` is its seat or left out, and `model` is one word. What else the helper has to know goes on the record: on its item, or in a notice."
        )
    }
}

/// Describes the first tool with the argument that names a helper's item.
pub fn described(tool: &mut Value) {
    let takes = tool.pointer_mut("/inputSchema/properties");
    if let Some(takes) = takes.and_then(Value::as_object_mut) {
        let about = "The item you were started on, as you were given it, where you were given one. Give it together with `seat` in your very first call: you keep that item.";
        takes.insert(ITEM.into(), json!({"type": "string", "description": about}));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_item_is_a_workspace_and_a_key() {
        let item = Item::named("zoo/ITEM-12").unwrap();
        assert_eq!(item.key, "ITEM-12");
        assert_eq!(item.to_string(), "zoo/ITEM-12");
        for wrong in [
            "ITEM-12",
            "/ITEM-12",
            "zoo/ITEM-",
            "zoo/ITEM-1a",
            "zoo/DEC-1",
            "a/b/ITEM-1",
            "the zoo/ITEM-1",
        ] {
            assert!(Item::named(wrong).is_none(), "{wrong}");
        }
    }

    #[test]
    fn a_text_is_read_with_its_blanks_in_any_order() {
        let start = Start::of("kit:hand=Do <item> on <seat>").unwrap();
        let (seat, item) = start.read("Do zoo/ITEM-1 on north").unwrap();
        assert_eq!(seat, "north");
        assert_eq!(item, Item::named("zoo/ITEM-1"));
        for wrong in [
            "Do zoo/ITEM-1 on north ",
            "Do zoo/ITEM-1 on zoo/north",
            "Do zoo/ITEM-1 on ",
            "do zoo/ITEM-1 on north",
        ] {
            assert!(start.read(wrong).is_none(), "{wrong}");
        }
    }

    #[test]
    fn a_start_serves_the_first_helper_that_came_after_it() {
        let of = |s: &str| Some(s.to_string());
        let starts = vec!["kit:hand=On <seat>".to_string()];
        let orders = Orders::new(starts, of("Go."), of("s"), of("i"), of("b"), true, true);
        let orders = orders.unwrap().unwrap();
        let input = json!({"subagent_type": "hand", "prompt": "On north"});
        let work = orders.start(&input).unwrap().unwrap();
        let kind = Some("kit:hand");
        orders.appears("early".into(), kind);
        orders.begin("call-1".into(), work.clone(), "first".into());
        orders.begin("call-2".into(), work.clone(), "second".into());
        orders.begin("call-2".into(), work.clone(), "second".into());
        orders.appears("early".into(), kind);
        orders.appears("other".into(), Some("kit:other"));
        for late in ["one", "two", "three"] {
            orders.appears(late.into(), kind);
        }
        for none in ["early", "never seen", "other", "three"] {
            assert!(orders.take(none, &work).is_none(), "{none}");
        }
        let taken = orders.take("two", &work).unwrap();
        assert_eq!(taken.by, "second");
        orders.give_back("two");
        assert_eq!(orders.take("two", &work).unwrap().by, "second");
        assert!(orders.take("two", &work).is_none());
        assert_eq!(orders.take("one", &work).unwrap().by, "first");
    }

    #[test]
    fn a_start_that_failed_has_no_place() {
        let of = |s: &str| Some(s.to_string());
        let starts = vec!["kit:hand=On <seat>".to_string()];
        let orders = Orders::new(starts, of("Go."), of("s"), of("i"), of("b"), true, true);
        let orders = orders.unwrap().unwrap();
        let input = json!({"subagent_type": "hand", "prompt": "On north"});
        let work = orders.start(&input).unwrap().unwrap();
        let kind = Some("kit:hand");
        orders.begin("call-1".into(), work.clone(), "first".into());
        orders.begin("call-2".into(), work.clone(), "second".into());
        orders.fails("call-1");
        orders.fails("call-1");
        orders.fails("never made");
        orders.appears("one".into(), kind);
        orders.appears("two".into(), kind);
        assert!(orders.take("two", &work).is_none());
        assert_eq!(orders.take("one", &work).unwrap().by, "second");
        // Nor does it serve the one that works from it. The next has its own.
        orders.fails("call-2");
        assert!(matches!(orders.work_of("one"), Some(Err(_))));
        orders.begin("call-3".into(), work.clone(), "third".into());
        orders.appears("three".into(), kind);
        assert_eq!(orders.take("three", &work).unwrap().by, "third");
    }

    #[test]
    fn a_helper_that_works_is_not_stopped_by_a_second_call() {
        let of = |s: &str| Some(s.to_string());
        let starts = vec!["kit:hand=On <seat>".to_string()];
        let orders = Orders::new(starts, of("Go."), of("s"), of("i"), of("b"), true, true);
        let orders = orders.unwrap().unwrap();
        orders.give("a".into(), Err("not yet".into()));
        orders.give("a".into(), Ok(None));
        orders.give("a".into(), Err("taken".into()));
        assert_eq!(orders.work_of("a"), Some(Ok(None)));
    }
}
