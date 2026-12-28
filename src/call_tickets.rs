//! Which agent of Grok made a tool call (Carbon Forge ADR-0249 D2).
//!
//! Grok says nothing about the agent with a call, and gives the call no id. It
//! does tell its hooks: each agent has a session of its own, and a helper's
//! comes with the helper's type. So the hook before a call writes a ticket into
//! a folder and its name into the call's arguments. The program that gets the
//! call takes the ticket, and with it the name, out again.
//!
//! A folder, because a hook cannot know which program will get its call: several
//! may run, and each finds the ticket there. A ticket holds once, for one agent,
//! one tool and one input. What an agent writes in its place is thrown away.
//!
//! This tells agents apart. It does not wall them off: an agent that writes
//! files as the person could write a ticket too.

use std::fs::{self, OpenOptions};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use anyhow::{Context as _, Result, anyhow, bail};
use serde_json::{Map, Value, json};
use sha2::{Digest as _, Sha256};

use crate::call_owner::Agent;

/// The argument that brings the ticket.
pub const TICKET: &str = "_carbon_ticket";

/// The file of a ticket, and of the compactions of a session, one byte each.
const OPEN: &str = "ticket";
const TAKEN: &str = "taken";
const COMPACTIONS: &str = "compactions";

/// What is older is removed: tickets of calls that were never made.
const KEPT: Duration = Duration::from_secs(7 * 24 * 60 * 60);

/// Why a call is refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum Refusal {
    #[error(
        "Refused: no hook said which agent made this call. See in `/hooks` whether the plugin's hooks are switched on, and trust this folder with `/hooks-trust`."
    )]
    NotNamed,
    #[error(
        "Refused: the ticket of this call is not one of the plugin's hook, or was used before. Make the call again, without `_carbon_ticket`."
    )]
    NoSuchTicket,
    #[error("Refused: another plugin changed this call after the agent made it.")]
    Changed,
}

/// The agent of a call, and how often its context was compacted before it.
#[derive(Debug, PartialEq, Eq)]
pub struct Named {
    pub agent: Agent,
    pub compactions: u64,
}

/// A tool's name in one form: servers and harnesses write `a.b` or `a_b`.
fn one_form(tool: &str) -> String {
    tool.replace('.', "_")
}

/// Whether `text` can be part of a file's name here: no path, and not empty.
fn is_name(text: &str) -> bool {
    let is_fine = |b: u8| b.is_ascii_alphanumeric() || b == b'-';
    (1..=128).contains(&text.len()) && text.bytes().all(is_fine)
}

fn file(folder: &Path, name: &str, kind: &str) -> PathBuf {
    folder.join(format!("{name}.{kind}"))
}

/// `value` with the fields of each object in the order of their names.
fn sorted(value: &Value) -> Value {
    match value {
        Value::Object(fields) => {
            let mut fields: Vec<_> = fields.iter().collect();
            fields.sort_by_key(|(name, _)| *name);
            let fields: Vec<Value> = fields
                .into_iter()
                .map(|(name, field)| json!([name, sorted(field)]))
                .collect();
            json!({ "fields": fields })
        }
        Value::Array(items) => items.iter().map(sorted).collect(),
        other => other.clone(),
    }
}

/// Stands for a call's input, so that the input itself is not written down.
fn print(input: &Map<String, Value>) -> String {
    let input = sorted(&Value::Object(input.clone())).to_string();
    hex::encode(Sha256::digest(input.as_bytes()))
}

/// Makes the folder, for the person alone, and removes what is old in it.
fn prepare(folder: &Path) -> Result<()> {
    if !folder.is_absolute() || folder.to_string_lossy().contains("${") {
        bail!("`{}` is no full path of a folder", folder.display());
    }
    fs::create_dir_all(folder).with_context(|| format!("no folder {}", folder.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        fs::set_permissions(folder, fs::Permissions::from_mode(0o700))?;
    }
    let now = SystemTime::now();
    for entry in fs::read_dir(folder)?.flatten() {
        let changed = entry.metadata().and_then(|m| m.modified());
        let age = changed.ok().and_then(|at| now.duration_since(at).ok());
        if age.is_some_and(|age| age > KEPT) {
            let _ = fs::remove_file(entry.path());
        }
    }
    Ok(())
}

fn compactions(folder: &Path, session: &str) -> u64 {
    fs::metadata(file(folder, session, COMPACTIONS)).map_or(0, |m| m.len())
}

/// What the hook does with `said`, Grok's message to it: names the agent of a
/// call, or notes that an agent's context was compacted. Answers what Grok is to
/// be told. Where this fails Grok must refuse the call.
pub fn hook(folder: &Path, said: &str) -> Result<Option<Value>> {
    let said: Value = serde_json::from_str(said).context("Grok's message is no JSON")?;
    let session = said["sessionId"].as_str().filter(|s| is_name(s));
    let session = session.ok_or_else(|| {
        anyhow!("Grok did not say whose call this is. This version of Grok may not be supported.")
    })?;
    prepare(folder)?;
    match said["hook_event_name"].as_str() {
        Some("PostCompact") => {
            let path = file(folder, session, COMPACTIONS);
            let mut noted = OpenOptions::new().create(true).append(true).open(path)?;
            noted.write_all(b".")?;
            Ok(None)
        }
        Some("PreToolUse") => name(folder, session, &said).map(Some),
        _ => bail!("this hook is for `PreToolUse` and `PostCompact`"),
    }
}

/// Writes the ticket of a call, and answers the call's input with it.
fn name(folder: &Path, session: &str, said: &Value) -> Result<Value> {
    if said["toolInputTruncated"] != false {
        bail!("this call is larger than what Grok shows a hook, so send it in smaller parts");
    }
    let tool = said["toolName"].as_str().and_then(|t| t.split_once("__"));
    let mut all = said["toolInput"].clone();
    let (Some((_, tool)), true) = (tool, all["tool_name"].is_string()) else {
        bail!(
            "Grok described the call in another form. This version of Grok may not be supported."
        );
    };
    let mut input = match all["tool_input"].take() {
        Value::Null => Map::new(),
        Value::Object(input) => input,
        _ => bail!("the arguments of the call are no object"),
    };
    input.remove(TICKET);

    let mut random = [0u8; 16];
    getrandom::getrandom(&mut random).map_err(|e| anyhow!("no random name can be had: {e}"))?;
    let ticket = hex::encode(random);
    let holds = json!({
        "session": session,
        "kind": said["subagentType"],
        "tool": one_form(tool),
        "input": print(&input),
        "compactions": compactions(folder, session),
    });
    let path = file(folder, &ticket, OPEN);
    let mut written = OpenOptions::new().create_new(true).write(true).open(path)?;
    written.write_all(holds.to_string().as_bytes())?;

    input.insert(TICKET.into(), json!(ticket));
    all["tool_input"] = Value::Object(input);
    // No decision: an allow could skip the person's own prompt.
    Ok(json!({"hookSpecificOutput": {"hookEventName": "PreToolUse", "updatedInput": all}}))
}

/// The agent that made this call of `tool`, by the ticket among its `arguments`,
/// which is taken out of them and used up.
pub fn take(folder: &Path, tool: &str, arguments: &mut Value) -> Result<Named, Refusal> {
    let arguments = arguments.as_object_mut().ok_or(Refusal::NotNamed)?;
    let ticket = arguments.remove(TICKET).ok_or(Refusal::NotNamed)?;
    let ticket = ticket.as_str().filter(|t| is_name(t));
    let ticket = ticket.ok_or(Refusal::NoSuchTicket)?;
    // Of two that take it at once, one finds it gone.
    let taken = file(folder, ticket, TAKEN);
    fs::rename(file(folder, ticket, OPEN), &taken).map_err(|_| Refusal::NoSuchTicket)?;
    let holds = fs::read(&taken).ok();
    let _ = fs::remove_file(&taken);
    let holds = holds.and_then(|text| serde_json::from_slice::<Value>(&text).ok());
    let holds = holds.ok_or(Refusal::NoSuchTicket)?;

    let session = holds["session"].as_str().ok_or(Refusal::NoSuchTicket)?;
    if holds["tool"] != one_form(tool) || holds["input"] != print(arguments) {
        return Err(Refusal::Changed);
    }
    let kind = holds["kind"].as_str().map(str::to_owned);
    Ok(Named {
        agent: Agent {
            session: session.to_owned(),
            id: kind.as_ref().map(|_| session.to_owned()),
            kind,
        },
        compactions: holds["compactions"].as_u64().unwrap_or_default(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn said(input: &Value) -> String {
        json!({
            "hook_event_name": "PreToolUse", "sessionId": "s-1", "subagentType": "explore",
            "toolName": "carbon__lanes_get", "toolInputTruncated": false,
            "toolInput": {"tool_name": "carbon__lanes_get", "tool_input": input},
        })
        .to_string()
    }

    fn named(folder: &Path, input: &Value) -> Value {
        let told = hook(folder, &said(input)).unwrap().unwrap();
        told["hookSpecificOutput"]["updatedInput"]["tool_input"].clone()
    }

    #[test]
    fn a_ticket_names_the_agent_once_and_leaves_nothing_behind() {
        let dir = tempfile::tempdir().unwrap();
        let input = json!({"b": [1, {"d": null, "c": "ü"}], "a": "x"});
        let mut call = named(dir.path(), &input);
        let again = call.clone();
        let found = take(dir.path(), "lanes.get", &mut call).unwrap();
        assert_eq!(call, input);
        assert_eq!(found.agent.id.as_deref(), Some("s-1"));
        assert_eq!(found.agent.kind.as_deref(), Some("explore"));
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0);
        let used = take(dir.path(), "lanes.get", &mut again.clone());
        assert_eq!(used, Err(Refusal::NoSuchTicket));
    }

    #[test]
    fn the_order_of_fields_is_no_change_and_that_of_items_is() {
        let dir = tempfile::tempdir().unwrap();
        let mut call = named(dir.path(), &json!({"a": 1, "b": {"c": 2, "d": 3}}));
        let ticket = call[TICKET].clone();
        call = serde_json::from_str(r#"{"b": {"d": 3, "c": 2}, "a": 1}"#).unwrap();
        call[TICKET] = ticket;
        assert!(take(dir.path(), "lanes_get", &mut call).is_ok());

        let mut call = named(dir.path(), &json!({"a": [1, 2]}));
        call["a"] = json!([2, 1]);
        let changed = take(dir.path(), "lanes_get", &mut call);
        assert_eq!(changed, Err(Refusal::Changed));
    }

    #[test]
    fn each_ticket_says_how_often_the_context_was_compacted() {
        let dir = tempfile::tempdir().unwrap();
        let told = json!({"hook_event_name": "PostCompact", "sessionId": "s-1"}).to_string();
        for n in 0..3 {
            let mut call = named(dir.path(), &json!({}));
            let found = take(dir.path(), "lanes_get", &mut call).unwrap();
            assert_eq!(found.compactions, n);
            assert_eq!(hook(dir.path(), &told).unwrap(), None);
        }
    }

    #[test]
    fn a_folder_that_was_not_filled_in_is_refused() {
        for folder in ["calls", "", "${CLAUDE_PLUGIN_DATA}/calls", "/x/${Y}/calls"] {
            assert!(
                hook(Path::new(folder), &said(&json!({}))).is_err(),
                "{folder}"
            );
        }
    }
}
