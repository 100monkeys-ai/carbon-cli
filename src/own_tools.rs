//! The tools `carbon mcp proxy --agents` has of its own, beside the server's
//! (Carbon Forge ADR-0249 D4). They do what an agent without a shell can't do
//! through the server alone: `materialize` writes a copy of a code tree into
//! one folder of the person's, `discard` deletes such a copy, and `watch`
//! waits for a run.
//!
//! Every file they touch is inside that folder. A copy's name is one plain
//! name, never a path, and a copy holds no link that leads out of it. The
//! person names the folder when the program starts; no agent can change it.

use std::cell::RefCell;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use serde_json::{Value, json};
use tokio::time::Instant;

use crate::marker;
use crate::materialize::{self, Options, Request, Selector};
use crate::mcp::McpClient;
use crate::session::Session;

pub const MATERIALIZE: &str = "materialize";
pub const DISCARD: &str = "discard";
pub const WATCH: &str = "watch";
pub const NAMES: [&str; 3] = [MATERIALIZE, DISCARD, WATCH];

/// The folder for copies where the person names none.
const DEFAULT_FOLDER: &str = "~/carbon";

/// How long `watch` waits by itself, at most, and between two looks, in seconds.
const WAIT_SECS: f64 = 60.0;
const MOST_SECS: f64 = 600.0;
const LOOK_SECS: u64 = 5;
/// The newest runs `watch` looks through.
const RUNS: u32 = 200;

pub struct OwnTools {
    /// As the person wrote it.
    folder: Option<String>,
    /// The server's tool that lists runs.
    runs: Option<String>,
    /// The copies a call works on now, in lower case.
    busy: RefCell<HashSet<String>>,
}

/// The folder for copies: as the person knows it, and with every link in it
/// followed.
struct Folder {
    shown: PathBuf,
    real: PathBuf,
}

/// Holds a copy's name while a call works on it.
struct Busy<'a> {
    names: &'a RefCell<HashSet<String>>,
    name: String,
}

impl Drop for Busy<'_> {
    fn drop(&mut self) {
        self.names.borrow_mut().remove(&self.name);
    }
}

fn optional(arguments: &Value, key: &str) -> Option<String> {
    let text = arguments[key].as_str()?.trim();
    (!text.is_empty()).then(|| text.to_string())
}

fn required(arguments: &Value, key: &str) -> Result<String> {
    optional(arguments, key).ok_or_else(|| anyhow!("Refused: `{key}` is missing."))
}

/// One plain name, which no filesystem reads as a path, a hidden file or the
/// folder itself.
fn is_plain(name: &str) -> bool {
    name.len() <= 64
        && name.starts_with(|c: char| c.is_ascii_alphanumeric())
        && !name.ends_with('.')
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
}

fn copy_name(arguments: &Value) -> Result<String> {
    let name = required(arguments, "name")?;
    if !is_plain(&name) {
        bail!(
            "Refused: `name` is one plain name of up to 64 letters, digits, `.`, `_` and `-`, not a path."
        );
    }
    Ok(name)
}

/// `raw` as a path, with `~` for the home folder.
fn full_path(raw: &str, home: Option<&Path>) -> Result<PathBuf> {
    let path = match raw.strip_prefix('~') {
        Some(rest) if rest.is_empty() || rest.starts_with(['/', '\\']) => {
            let home = home.ok_or_else(|| anyhow!("Refused: there is no home folder here."))?;
            home.join(rest.trim_start_matches(['/', '\\']))
        }
        _ => PathBuf::from(raw),
    };
    if !path.is_absolute() {
        bail!("Refused: the folder for copies, `{raw}`, is not a full path. A person sets it.");
    }
    Ok(path)
}

/// Makes the folder where it is missing, for this user alone.
#[cfg(unix)]
fn make_folder(path: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::DirBuilderExt as _;
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(path)
}

#[cfg(not(unix))]
fn make_folder(path: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(path)
}

/// A session for one call: in the workspace, and the instance, it names.
fn session(client: Rc<McpClient>, arguments: &Value) -> Result<Session> {
    let workspace = required(arguments, "workspace")?;
    let instance = optional(arguments, "instance");
    Ok(Session::new(client, workspace, instance))
}

fn described(name: &str, about: &str, properties: Value, required: &[&str]) -> Value {
    json!({
        "name": name,
        "description": about,
        "inputSchema": {"type": "object", "properties": properties, "required": required},
    })
}

impl OwnTools {
    /// `folder` is where copies go, and `runs` names the server's tool that
    /// lists runs. Without it there is no `watch`.
    pub fn new(folder: Option<String>, runs: Option<String>) -> Self {
        Self {
            folder,
            runs,
            busy: RefCell::default(),
        }
    }

    /// The tool that lists runs.
    pub fn runs(&self) -> Option<&str> {
        self.runs.as_deref()
    }

    /// These tools as `tools/list` describes them; `watch` where the server
    /// `has_runs`.
    pub fn described(&self, has_runs: bool) -> Vec<Value> {
        let text = |about: &str| json!({"type": "string", "description": about});
        let workspace = text("The workspace, by its id or its name.");
        let instance = text("The instance a workspace's name is looked up in.");
        let name = text("The copy's name: one plain name, not a path.");
        let mut tools = vec![
            described(
                MATERIALIZE,
                "Write a copy of a code tree into the folder for copies, each file checked against the record. The copy is for reading and searching with your own file tools, and is read-only: change code on a lane. Answers where the copy is. Discard it when you are done.",
                json!({
                    "workspace": workspace,
                    "instance": instance,
                    "tree": text("The code tree, by its path or its id."),
                    "name": name,
                    "lane": text("Read the tree through this open lane. Without it, the trunk."),
                    "path_prefix": text("Only the entries under this path."),
                }),
                &["tree", "name"],
            ),
            described(
                DISCARD,
                "Delete a copy that `materialize` wrote.",
                json!({"name": name}),
                &["name"],
            ),
        ];
        if has_runs {
            tools.push(described(
                WATCH,
                "Wait until a run has ended, and answer its record. If it has not ended in time, the answer says so; call this again to go on waiting.",
                json!({
                    "workspace": workspace,
                    "instance": instance,
                    "run": text("The run's id."),
                    "tree": text("The run's code tree. It finds a run that is no longer among the newest."),
                    "lane": text("The run's lane, for the same."),
                    "seconds": {"type": "number", "description": "How long to wait, up to 600 (default 60)."},
                }),
                &["run"],
            ));
        }
        tools
    }

    /// The folder for copies, made where it is missing.
    fn folder(&self) -> Result<Folder> {
        let raw = self.folder.as_deref().unwrap_or(DEFAULT_FOLDER);
        let home = dirs::home_dir();
        let shown = full_path(raw, home.as_deref())?;
        make_folder(&shown).with_context(|| format!("cannot make {}", shown.display()))?;
        let real = shown
            .canonicalize()
            .with_context(|| format!("cannot resolve {}", shown.display()))?;
        let home = home.and_then(|h| h.canonicalize().ok());
        if real.parent().is_none() || home.is_some_and(|h| h.starts_with(&real)) {
            bail!(
                "Refused: the folder for copies is {}, which holds the home folder or is it. A person has to choose another.",
                shown.display()
            );
        }
        Ok(Folder { shown, real })
    }

    fn busy(&self, name: &str) -> Result<Busy<'_>> {
        let name = name.to_ascii_lowercase();
        if !self.busy.borrow_mut().insert(name.clone()) {
            bail!("Refused: another call works on the copy `{name}` now. Try again after it.");
        }
        Ok(Busy {
            names: &self.busy,
            name,
        })
    }

    /// Writes a copy of a code tree.
    pub async fn materialize(&self, client: Rc<McpClient>, arguments: &Value) -> Result<Value> {
        let name = copy_name(arguments)?;
        let selector = optional(arguments, "lane").map_or(Selector::Trunk, Selector::Lane);
        let mut request = Request::new(required(arguments, "tree")?, selector);
        request.path_prefix = optional(arguments, "path_prefix");
        let session = session(client, arguments)?;

        let _busy = self.busy(&name)?;
        let folder = self.folder()?;
        let place = folder.real.join(&name);
        if place.symlink_metadata().is_ok() {
            bail!(
                "Refused: there is already something named `{name}` in the folder for copies. Discard that copy, or choose another name."
            );
        }
        let options = Options {
            read_only: true,
            for_agents: true,
            ..Options::default()
        };
        let report = materialize::materialize(&session, &request, &place, &options).await?;
        Ok(json!({
            "copy": folder.shown.join(&name).display().to_string(),
            "files": report.files,
            "bytes": report.bytes,
            "revision_id": report.revision_id,
            "composition_hash": report.composition_hash,
            "manifest_sha256": report.manifest_sha256,
            "partial": report.partial,
            "skipped": report.skipped,
            "notes": report.notes,
        }))
    }

    /// Deletes a copy. Anything else in the folder stays.
    pub async fn discard(&self, arguments: &Value) -> Result<Value> {
        let name = copy_name(arguments)?;
        let _busy = self.busy(&name)?;
        let place = self.folder()?.real.join(&name);
        let is_dir = |path: &Path| path.symlink_metadata().is_ok_and(|m| m.is_dir());
        let mark = place.join(marker::DIR);
        let is_marked = mark
            .join(marker::FILE)
            .symlink_metadata()
            .is_ok_and(|m| m.is_file());
        let is_ours = || marker::at(&place).is_some_and(|m| m.for_agents);
        if !(is_dir(&place) && is_dir(&mark) && is_marked && is_ours()) {
            bail!(
                "Refused: `{name}` is not a copy that `materialize` wrote, so it is not deleted."
            );
        }
        tokio::task::spawn_blocking(move || std::fs::remove_dir_all(place))
            .await?
            .with_context(|| format!("deleting the copy `{name}`"))?;
        Ok(json!({"discarded": name}))
    }

    /// Waits until a run has ended, or the time is up.
    pub async fn watch(&self, client: Rc<McpClient>, arguments: &Value) -> Result<Value> {
        let run = required(arguments, "run")?;
        let Some(tool) = self.runs() else {
            bail!("Refused: there is no tool `{WATCH}` here.");
        };
        let session = session(client, arguments)?;
        let mut asked = json!({"limit": RUNS});
        for key in ["tree", "lane"] {
            if let Some(value) = optional(arguments, key) {
                asked[key] = json!(value);
            }
        }
        let seconds = arguments["seconds"].as_f64().unwrap_or(WAIT_SECS);
        let end = Instant::now() + Duration::from_secs_f64(seconds.clamp(0.0, MOST_SECS));
        loop {
            let answer = session.call(tool, asked.clone()).await?;
            let runs = answer["runs"].as_array();
            let Some(found) = runs.and_then(|runs| runs.iter().find(|r| r["id"] == run)) else {
                bail!(
                    "Refused: the run `{run}` is not among the newest {RUNS} here. Name its `tree` or its `lane` too."
                );
            };
            let has_ended = !found["finished_at"].is_null();
            let left = end.saturating_duration_since(Instant::now());
            if has_ended || left.is_zero() {
                return Ok(json!({"ended": has_ended, "run": found}));
            }
            tokio::time::sleep(left.min(Duration::from_secs(LOOK_SECS))).await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_copys_name_is_no_path() {
        for name in ["a", "carbon-cli", "fix_1.2", "9"] {
            assert!(is_plain(name), "{name}");
        }
        for name in [
            "", ".", "..", ".git", "a/b", "a\\b", "/a", "c:", "a.", "-a", "ä", "a b",
        ] {
            assert!(!is_plain(name), "{name}");
        }
        assert!(!is_plain(&"a".repeat(65)));
    }

    #[test]
    fn the_folder_is_a_full_path_or_under_home() {
        let home = std::env::temp_dir();
        let at = |raw: &str| full_path(raw, Some(&home));
        assert_eq!(at("~/carbon").unwrap(), home.join("carbon"));
        assert_eq!(at("~").unwrap(), home.join(""));
        let full = home.join("x");
        assert_eq!(at(full.to_str().unwrap()).unwrap(), full);
        for wrong in ["copies", "./copies", "../copies", "~other/copies"] {
            assert!(at(wrong).is_err(), "{wrong}");
        }
        assert!(full_path("~/carbon", None).is_err());
    }
}
