//! The tools `carbon mcp proxy --agents` has of its own, beside the server's
//! (Carbon Forge ADR-0249 D4). They do what an agent without a shell can't do
//! through the server alone: `materialize` writes a copy of a code tree into
//! one folder of the person's, `discard` deletes such a copy, `patch` changes
//! code on a lane and takes new files from the folder, `land` lands what was
//! tested, `publish` pushes a cut, and `watch` waits for a run.
//!
//! Every file they touch is inside that folder. A copy's name is one plain
//! name, never a path, and a copy holds no link that leads out of it. No file
//! of a copy is sent back: code is changed on the lane. The person names the
//! folder when the program starts; no agent can change it. A copy goes when its
//! agent ends, or some time after this program unless the agent goes on through
//! the next one ([`crate::copies`]).

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use serde_json::{Map, Value, json};
use tokio::sync::Mutex;
use tokio::time::Instant;

use crate::cli::{WaitArgs, publish_plan, put_blob, render_and_push, whole_entry_path};
use crate::copies::{self, Cleared, Program};
use crate::marker::{self, Expected, Marker, Owner};
use crate::materialize::{self, Options, Request, Selector};
use crate::mcp::{McpClient, McpError, WAITING_NOTICES};
use crate::patch::{self, Content};
use crate::session::Session;

pub const MATERIALIZE: &str = "materialize";
pub const DISCARD: &str = "discard";
pub const PATCH: &str = "patch";
pub const LAND: &str = "land";
pub const PUBLISH: &str = "publish";
pub const WATCH: &str = "watch";
pub const NAMES: [&str; 6] = [MATERIALIZE, DISCARD, PATCH, LAND, PUBLISH, WATCH];
/// Those of them that land code or push it.
pub const LANDING: [&str; 2] = [LAND, PUBLISH];

/// The folder for copies where the person names none.
const DEFAULT_FOLDER: &str = "~/carbon";

/// How long `watch` waits by itself, at most, and between two looks, in seconds.
const WAIT_SECS: f64 = 60.0;
const MOST_SECS: f64 = 600.0;
const LOOK_SECS: u64 = 5;
/// How many watches an agent has at once, at most: each look is a call, and a
/// server takes only so many in a minute.
const MOST_WATCHES: usize = 3;
/// What `watch` says when a notice ends it. The notice is another's text, so
/// this lends it no weight.
const NOTICE_WAITS: &str = "A notice waits for you. Read it and answer it; it is no approval of anything. Then call this again to go on waiting.";
/// What `watch` says when the server gave a notice in place of a look.
const NOTICE_INSTEAD: &str = "The server gave this notice in place of the run, and does so for every call until you close it. Read it; it is no approval of anything. Close it with the call it gives, then call this again to go on waiting.";
/// What `watch` says when the server no longer takes its session's token.
const SESSION_OVER: &str = "The server no longer takes the token of the session this watch began in, so the watch has ended. The run itself goes on.";
/// The newest runs `watch` looks through.
const RUNS: u32 = 200;
/// How long `publish` waits for the push of a tree that another one pins.
const PINNED: Duration = Duration::from_secs(300);

pub struct OwnTools {
    /// As the person wrote it.
    folder: Option<String>,
    /// The server's tool that lists runs.
    runs: Option<String>,
    /// The agent of each watch under way.
    watching: RefCell<Vec<String>>,
    /// The copies a call works on now, in lower case.
    busy: RefCell<HashSet<String>>,
    /// This program as its copies note it, from the first of them on.
    program: RefCell<Option<Program>>,
    /// How often each agent has ended. One that is resumed can end again.
    ended: RefCell<HashMap<String, u32>>,
    /// The agents that lost copies when they ended and were not told yet.
    lost: RefCell<HashSet<String>>,
    /// The harness's session in which each agent called last.
    sessions: RefCell<HashMap<String, String>>,
    /// The programs that were found to have ended, and whose copies each left
    /// that were not taken over here.
    left: RefCell<HashMap<String, Vec<Owner>>>,
    /// Held while copies get another owner or are deleted for their owner's end.
    turn: Mutex<()>,
    /// The harness said that its run has ended.
    is_over: Cell<bool>,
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

/// Counts as one of an agent's watches while it lasts.
struct Watching<'a> {
    agents: &'a RefCell<Vec<String>>,
    agent: String,
}

impl Drop for Watching<'_> {
    fn drop(&mut self) {
        let mut agents = self.agents.borrow_mut();
        if let Some(at) = agents.iter().position(|a| *a == self.agent) {
            agents.swap_remove(at);
        }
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

/// Work on files, on a thread of its own.
async fn aside<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static) -> Result<T> {
    Ok(tokio::task::spawn_blocking(work).await?)
}

/// The file `named` in `folder`, with every link followed. One outside the
/// folder is refused in the same words as one that is not there: what else is
/// on the disk is not told.
fn file_in(folder: &Folder, named: &str) -> Result<PathBuf> {
    let file = folder.real.join(named).canonicalize().ok();
    let Some(file) = file.filter(|f| f.starts_with(&folder.real) && f.is_file()) else {
        bail!("Refused: there is no file `{named}` in the folder for copies.");
    };
    let mut above = file
        .ancestors()
        .skip(1)
        .take_while(|dir| dir.starts_with(&folder.real));
    let is_copy = |dir: &Path| {
        let mark = dir.join(marker::DIR).join(marker::FILE);
        mark.symlink_metadata().is_ok()
    };
    if above.any(is_copy) {
        bail!(
            "Refused: `{named}` is part of a copy, and a copy is never sent back. Change the code on the lane with operations of `patch`."
        );
    }
    Ok(file)
}

/// Hands on what the agent gave under `keys`, as it is.
fn hand_on(sent: &mut Value, arguments: &Value, keys: &[&str]) {
    for key in keys {
        if !arguments[*key].is_null() {
            sent[*key] = arguments[*key].clone();
        }
    }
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
            watching: RefCell::default(),
            program: RefCell::default(),
            ended: RefCell::default(),
            lost: RefCell::default(),
            sessions: RefCell::default(),
            left: RefCell::default(),
            turn: Mutex::default(),
            is_over: Cell::new(false),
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
        let key =
            text("Send a call that got no answer again with the same key: nothing is done twice.");
        let waits = json!({
            "type": "object",
            "description": "Only where the server asks for it. It goes to the person who decides.",
        });
        let operation = json!({
            "op": {"type": "string", "enum": ["patch", "upsert", "remove", "move"]},
            "entry_path": text("The file's path in the tree."),
            "old_string": text("patch: the text to replace. It must be there once, unless `replace_all`."),
            "new_string": text("patch: the text in its place."),
            "replace_all": {"type": "boolean"},
            "content_text": text("upsert: the file's whole text."),
            "from_file": text("upsert, in place of `content_text`: a file in the folder for copies, by its path there."),
            "replaces": text("upsert over a file that is there, or patch of all its lines: `generated`, `vendored` or `rewrite`."),
            "to_path": text("move: the new path."),
            "mode": text("The file's git mode, such as 100755."),
        });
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
                    "through": text("With `lane`: read it only up to this checkpoint, for example to see a test fail before its mend."),
                    "revision": {"type": "integer", "description": "The tree as it was at this revision, in place of `lane`."},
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
            described(
                PATCH,
                "Change code on an open lane, as one patch. Change a file with `patch` operations. A new or generated file may come from the folder for copies, by `from_file`; no file of a copy is sent back.",
                json!({
                    "workspace": workspace,
                    "instance": instance,
                    "tree": text("The code tree, by its path."),
                    "lane": text("The open lane the patch is stored on."),
                    "intent": text("What the change is for."),
                    "copy": text("The name of the copy you read. It says what each entry held that you replace, remove or move whole."),
                    "checkpoint": text("Name the patch as a checkpoint of the lane."),
                    "idempotency_key": key,
                    "operations": {
                        "type": "array",
                        "description": "Applied in order, 200 at most.",
                        "items": {
                            "type": "object",
                            "properties": operation,
                            "required": ["op", "entry_path"],
                        },
                    },
                }),
                &["tree", "lane", "intent", "operations"],
            ),
            described(
                LAND,
                "Land an open lane, if it still is what you tested. Name that by the `copy` you made of the lane, or by its `composition_hash`. If the lane or the trunk under it has changed since, nothing lands.",
                json!({
                    "workspace": workspace,
                    "instance": instance,
                    "lane": text("The lane."),
                    "intent": text("What the landing is for."),
                    "copy": text("The name of a copy of this lane, as tested."),
                    "composition_hash": text("The composition hash of what was tested."),
                    "explanation": waits,
                    "advice": waits,
                    "idempotency_key": key,
                }),
                &["lane", "intent"],
            ),
            described(
                PUBLISH,
                "Render a cut and queue the push of its code trees to their remotes. Name each tree that is pushed with its remote, those that a named one pins too: the person who is asked sees this list. If it is not exactly what would be pushed, nothing is, and the refusal gives the right list. A tree whose remote holds the cut already is not pushed again. A queued push has not reached its remote yet: `archives.deploy_status` shows when it has.",
                json!({
                    "workspace": workspace,
                    "instance": instance,
                    "cut": text("The cut's name."),
                    "trees": {
                        "type": "array",
                        "description": "All that is pushed.",
                        "items": {
                            "type": "object",
                            "properties": {
                                "tree": text("The code tree, by its path."),
                                "remote": text("Its remote, as `trees.get` answers it in `archive_remote`."),
                            },
                            "required": ["tree", "remote"],
                        },
                    },
                }),
                &["cut", "trees"],
            ),
        ];
        if has_runs {
            tools.push(described(
                WATCH,
                "Wait until a run has ended, and answer its record. If it has not ended in time, or a notice waits for you before that, the answer says so. Acknowledge the notice, then call this again to go on waiting.",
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

    /// Where the folder for copies is, as the person knows it.
    fn shown(&self) -> Result<PathBuf> {
        let raw = self.folder.as_deref().unwrap_or(DEFAULT_FOLDER);
        full_path(raw, dirs::home_dir().as_deref())
    }

    /// The folder for copies, made where it is missing.
    fn folder(&self) -> Result<Folder> {
        let shown = self.shown()?;
        make_folder(&shown).with_context(|| format!("cannot make {}", shown.display()))?;
        let real = shown
            .canonicalize()
            .with_context(|| format!("cannot resolve {}", shown.display()))?;
        let home = dirs::home_dir().and_then(|h| h.canonicalize().ok());
        if real.parent().is_none() || home.is_some_and(|h| h.starts_with(&real)) {
            bail!(
                "Refused: the folder for copies is {}, which holds the home folder or is it. A person has to choose another.",
                shown.display()
            );
        }
        Ok(Folder { shown, real })
    }

    fn watching(&self, agent: &str) -> Result<Watching<'_>> {
        let mut agents = self.watching.borrow_mut();
        if agents.iter().filter(|a| *a == agent).count() >= MOST_WATCHES {
            bail!(
                "Refused: you have {MOST_WATCHES} watches under way, and that is the most. Call this again when one of them has ended."
            );
        }
        agents.push(agent.to_string());
        Ok(Watching {
            agents: &self.watching,
            agent: agent.to_string(),
        })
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

    /// What a copy notes that `agent` makes in `folder` now.
    fn owner(&self, folder: &Path, agent: &str) -> Option<Owner> {
        let mut program = self.program.borrow_mut();
        if !program.as_ref().is_some_and(Program::is_noted) {
            *program = Program::begin(folder);
        }
        program.as_ref().map(|p| self.as_owner(p, agent))
    }

    fn as_owner(&self, program: &Program, agent: &str) -> Owner {
        let sessions = self.sessions.borrow();
        program.owner(sessions.get(agent).map_or("", String::as_str), agent)
    }

    /// What `agent` is noted as by the program that makes copies now; none
    /// where no copy was begun. It does not wait, so its borrow ends with it:
    /// a caller that waits holds none. A guard that is dropped by hand in a
    /// function that waits still counts as held over the wait.
    fn owner_if_any(&self, agent: &str) -> Option<Owner> {
        let program = self.program.borrow();
        program.as_ref().map(|p| self.as_owner(p, agent))
    }

    /// `agent` calls, in the harness's `session`. Where it made copies through a
    /// program of the same run that has ended since, they are this one's now.
    pub async fn goes_on(&self, agent: &str, session: &str) -> Result<()> {
        let _turn = self.turn.lock().await;
        let before = self
            .sessions
            .borrow_mut()
            .insert(agent.into(), session.into());
        if !self.shown()?.is_dir() {
            return Ok(());
        }
        let folder = self.folder()?.real;
        // The next program will know the agent by the session it has now.
        if before.is_some_and(|before| before != session) {
            if let Some(own) = self.owner_if_any(agent) {
                let folder = folder.clone();
                aside(move || copies::give(&folder, |o| o.is_same_here(&own), &own)).await?;
            }
        }

        let known: HashSet<String> = self.left.borrow().keys().cloned().collect();
        let place = folder.clone();
        let found = aside(move || copies::left_over(&place, &known)).await?;
        self.left.borrow_mut().extend(found);
        let is_its = |o: &Owner| o.agent == agent && o.session == session;
        let from: Vec<String> = self
            .left
            .borrow()
            .iter()
            .filter(|(_, owners)| owners.iter().any(is_its))
            .map(|(program, _)| program.clone())
            .collect();
        for program in from {
            let Some(own) = self.owner(&folder, agent) else {
                break;
            };
            let (place, dead) = (folder.clone(), program.clone());
            let is_settled = aside(move || copies::take_over(&place, &dead, &own)).await?;
            if let Some(owners) = self.left.borrow_mut().get_mut(&program) {
                owners.retain(|o| !(is_settled && is_its(o)));
            }
        }
        Ok(())
    }

    fn times_ended(&self, agent: &str) -> u32 {
        self.ended.borrow().get(agent).copied().unwrap_or_default()
    }

    /// Deletes the copies of a helper that has ended, in the harness's
    /// `session`. It may not have called through this program yet.
    pub async fn agent_ended(&self, agent: &str, session: &str) -> Result<()> {
        *self.ended.borrow_mut().entry(agent.into()).or_default() += 1;
        // What can't be taken over goes with the time of its own program.
        let _ = self.goes_on(agent, session).await;
        let _turn = self.turn.lock().await;
        let Some(owner) = self.owner_if_any(agent) else {
            return Ok(());
        };
        let folder = self.folder()?.real;
        let clear = move || copies::clear(&folder, |_, noted| noted.is_same_here(&owner));
        if !aside(clear).await?.deleted.is_empty() {
            self.lost.borrow_mut().insert(agent.into());
        }
        Ok(())
    }

    /// Whether `agent` is to be told that its copies are gone; yes only once.
    pub fn take_loss(&self, agent: &str) -> bool {
        self.lost.borrow_mut().remove(agent)
    }

    /// `agent` was not told after all: nobody read the answer.
    pub fn put_back_loss(&self, agent: String) {
        self.lost.borrow_mut().insert(agent);
    }

    /// Deletes the copies made through this program: the harness says that its
    /// run has ended, so nobody goes on with them.
    pub async fn run_ended(&self) -> Result<()> {
        self.is_over.set(true);
        let _turn = self.turn.lock().await;
        let program = self.program.borrow_mut().take();
        if let Some(program) = program {
            let folder = self.folder()?.real;
            let clear = move || {
                program.clear(&folder);
                program
            };
            let program = aside(clear).await?;
            // A copy may have been begun meanwhile, through a new one.
            self.program.borrow_mut().get_or_insert(program);
        }
        Ok(())
    }

    /// This program ends. Its copies wait for the next one, unless the run has
    /// ended too. From the end of the input alone nobody can tell.
    pub async fn end(&self) -> Result<()> {
        let _turn = self.turn.lock().await;
        let program = self.program.borrow_mut().take();
        if let Some(program) = program {
            let folder = self.folder()?.real;
            let is_over = self.is_over.get();
            let end = move || {
                if is_over {
                    program.clear(&folder);
                }
                program.end(&folder);
            };
            aside(end).await?;
        }
        Ok(())
    }

    /// Deletes the copies that nobody took over in time after their program had
    /// ended. Answers the folder too, which is not made for it.
    pub async fn clear_left_over(&self) -> Result<(PathBuf, Cleared)> {
        let _turn = self.turn.lock().await;
        let shown = self.shown()?;
        if !shown.is_dir() {
            return Ok((shown, Cleared::default()));
        }
        let folder = self.folder()?.real;
        let cleared = aside(move || copies::clear_left_over(&folder)).await?;
        Ok((shown, cleared))
    }

    /// Writes a copy of a code tree for `agent`.
    pub async fn materialize(
        &self,
        client: Rc<McpClient>,
        agent: &str,
        arguments: &Value,
    ) -> Result<Value> {
        let name = copy_name(arguments)?;
        let through = optional(arguments, "through");
        let revision = arguments.get("revision").filter(|r| !r.is_null());
        let selector = match (optional(arguments, "lane"), revision) {
            (Some(_), Some(_)) => bail!("Refused: name a lane or a revision, not both."),
            (Some(lane), None) => Selector::Lane(lane),
            (None, _) if through.is_some() => {
                bail!("Refused: `through` is a checkpoint of a lane. Name the lane in `lane`.")
            }
            (None, Some(revision)) => match revision.as_u64() {
                Some(revision) => Selector::Revision(revision),
                None => bail!("Refused: `revision` is a whole number."),
            },
            (None, None) => Selector::Trunk,
        };
        let mut request = Request::new(required(arguments, "tree")?, selector);
        request.through = through;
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
        let owner = self.owner(&folder.real, agent);
        let options = Options {
            read_only: true,
            for_agents: true,
            owner: owner.clone(),
            ..Options::default()
        };
        let ended = self.times_ended(agent);
        let report = materialize::materialize(&session, &request, &place, &options).await?;
        // Its end found no copy here yet, and may be the last one reported.
        if let Some(owner) = owner.filter(|_| self.times_ended(agent) != ended) {
            let is_it = move |at: &str, noted: &Owner| at == name && noted.is_same_here(&owner);
            aside(move || copies::clear(&folder.real, is_it)).await?;
            bail!(
                "Refused: you finished while this copy was written, so it was deleted. Make it again if you still need it."
            );
        }
        Ok(json!({
            "copy": folder.shown.join(&name).display().to_string(),
            "files": report.files,
            "bytes": report.bytes,
            "revision_id": report.revision_id,
            "through": report.through,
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
        if copies::at(&place).is_none() {
            bail!(
                "Refused: `{name}` is not a copy that `materialize` wrote, so it is not deleted."
            );
        }
        tokio::task::spawn_blocking(move || std::fs::remove_dir_all(place))
            .await?
            .with_context(|| format!("deleting the copy `{name}`"))?;
        Ok(json!({"discarded": name}))
    }

    /// What the copy `name` holds, by its marker.
    fn copy(&self, name: &str) -> Result<Marker> {
        let folder = is_plain(name).then(|| self.folder()).transpose()?;
        folder
            .and_then(|folder| copies::at(&folder.real.join(name)))
            .ok_or_else(|| anyhow!("Refused: `materialize` wrote no copy `{name}`."))
    }

    /// One operation as the server takes it, and the bytes to store first
    /// where its file is no text.
    fn operation(&self, operation: &Value) -> Result<(Value, Option<Vec<u8>>)> {
        let mut op = operation.clone();
        for key in ["entry_path", "to_path"] {
            if op[key].as_str().is_some_and(marker::is_marker_path) {
                bail!(
                    "Refused: `{}` belongs to a copy, not to the code.",
                    marker::marker_path()
                );
            }
        }
        let from_file = op.as_object_mut().and_then(|op| op.remove("from_file"));
        let Some(from_file) = from_file else {
            return Ok((op, None));
        };
        let others = ["content_text", "sha256", "commit", "ref"];
        let has_other = others.iter().any(|key| !op[*key].is_null());
        let Some(named) = from_file
            .as_str()
            .filter(|_| op["op"] == "upsert" && !has_other)
        else {
            bail!("Refused: `from_file` is the content of an `upsert`, in place of any other.");
        };
        let content = patch::read_content(&file_in(&self.folder()?, named)?)?;
        Ok(match content {
            Content::Text(text) => {
                op["content_text"] = json!(text);
                (op, None)
            }
            Content::Binary(bytes) => (op, Some(bytes)),
        })
    }

    /// Stores one patch on a lane; it never lands anything.
    pub async fn patch(&self, client: Rc<McpClient>, arguments: &Value) -> Result<Value> {
        let tree = required(arguments, "tree")?;
        let mut sent = json!({
            "path": tree,
            "lane": required(arguments, "lane")?,
            "intent": required(arguments, "intent")?,
        });
        hand_on(&mut sent, arguments, &["checkpoint", "idempotency_key"]);
        let session = session(client, arguments)?;
        let base = optional(arguments, "copy")
            .map(|name| self.copy(&name))
            .transpose()?;
        if base
            .as_ref()
            .is_some_and(|m| !m.describes(session.workspace(), &tree))
        {
            bail!(
                "Refused: the copy is not of `{tree}` in this workspace. Name both as you did for `materialize`."
            );
        }

        // All of them are looked at before anything is sent.
        let asked = arguments["operations"].as_array();
        let mut operations = asked
            .into_iter()
            .flatten()
            .map(|op| self.operation(op))
            .collect::<Result<Vec<_>>>()?;
        if operations.is_empty() {
            bail!("Refused: `operations` is missing, or it is no list.");
        }
        // The base of an entry is what it held in the copy. The server refuses
        // a whole entry it holds and this call names no base for.
        let mut held = Map::new();
        for (op, _) in &operations {
            let (Some(base), Some(path)) = (&base, whole_entry_path(op)) else {
                continue;
            };
            let value = match base.expected(path) {
                Expected::Hash(hash) => json!(hash),
                Expected::Absent | Expected::Link => Value::Null,
                Expected::Unknown => continue,
            };
            held.entry(path).or_insert(value);
        }
        if !held.is_empty() {
            sent["expected_entries"] = Value::Object(held);
        }
        for (op, bytes) in &mut operations {
            if let Some(bytes) = bytes {
                op["sha256"] = json!(put_blob(&session, bytes).await?);
            }
        }
        sent["operations"] = operations.into_iter().map(|(op, _)| op).collect();
        Ok(session.call("trees.apply_patch", sent).await?)
    }

    /// Lands a lane, if it still is what was tested.
    pub async fn land(&self, client: Rc<McpClient>, arguments: &Value) -> Result<Value> {
        let lane = required(arguments, "lane")?;
        let intent = required(arguments, "intent")?;
        let session = session(client, arguments)?;
        let named = optional(arguments, "composition_hash");
        let tested = match (named, optional(arguments, "copy")) {
            (Some(hash), None) => hash,
            (None, Some(name)) => {
                let copy = self.copy(&name)?;
                let is_of_it =
                    copy.workspace == session.workspace() && copy.lane.as_ref() == Some(&lane);
                let Some(hash) = copy.composition_hash.filter(|_| is_of_it) else {
                    bail!("Refused: `{name}` is no copy of the lane `{lane}` in this workspace.");
                };
                hash
            }
            _ => bail!(
                "Refused: name what was tested in one way, by `copy` or by `composition_hash`."
            ),
        };
        let mut sent =
            json!({"label": lane, "intent": intent, "expected_composition_hash": tested});
        let others = ["explanation", "advice", "idempotency_key"];
        hand_on(&mut sent, arguments, &others);
        Ok(session.call("lanes.land", sent).await?)
    }

    /// Renders a cut and queues the pushes of its trees.
    pub async fn publish(&self, client: Rc<McpClient>, arguments: &Value) -> Result<Value> {
        let cut = required(arguments, "cut")?;
        let session = session(client, arguments)?;
        let mut named = Vec::new();
        for given in arguments["trees"].as_array().into_iter().flatten() {
            let tree = required(given, "tree")?;
            named.push((tree, optional(given, "remote")));
        }
        let trees = named.iter().map(|(tree, _)| tree.clone()).collect();
        let mut plan = publish_plan(&session, &cut, trees).await?;
        let remotes = plan.remotes();
        let is_named =
            |pushed: &(String, Option<String>)| pushed.1.is_some() && named.contains(pushed);
        let is_all = named.len() == remotes.len() && remotes.iter().all(is_named);
        if named.is_empty() || !is_all {
            let list: Value = remotes
                .into_iter()
                .map(|(tree, remote)| json!({"tree": tree, "remote": remote}))
                .collect();
            bail!(
                "Refused, and nothing was rendered: `trees` has to name all that would be pushed, each tree with its remote. That is {list}. Look whether all of it may go there, then call again with this list. A tree without a remote can't be pushed."
            );
        }
        plan.anyway.clear();
        let wait = WaitArgs {
            wait: false,
            timeout: PINNED,
            interval: Duration::from_secs(LOOK_SECS),
            no_runs_grace: Duration::ZERO,
        };
        let mut published = Vec::new();
        let done = render_and_push(&session, &cut, &plan, &wait, &mut published).await;
        if let Err(e) = done {
            let pushed: Vec<&str> = published
                .iter()
                .filter(|p| !p["push"].is_null())
                .filter_map(|p| p["tree"].as_str())
                .collect();
            if pushed.is_empty() {
                return Err(e);
            }
            let before = format!("Pushed before that: {}", pushed.join(", "));
            return Err(e.context(before));
        }
        Ok(json!({"published": published}))
    }

    /// Waits until a run has ended, a notice waits for the agent, or the time
    /// is up. Each look counts as a call of the agent's session, and past a
    /// notice the server answers only a few more. So a watch ends there and
    /// leaves them to the agent. It also ends with the session it began in, and
    /// looks no more once the harness `is_given_up` on its answer.
    pub async fn watch(
        &self,
        client: Rc<McpClient>,
        agent: &str,
        arguments: &Value,
        is_given_up: impl Fn() -> bool,
    ) -> Result<Value> {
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
        let _watching = self.watching(agent)?;
        let mut last: Option<Value> = None;
        loop {
            let answer = match session.call(tool, asked.clone()).await {
                Ok(answer) => answer,
                Err(e) => {
                    let Some(run) = last else {
                        return Err(e.into());
                    };
                    let mut done = json!({"ended": false, "run": run});
                    if let Some(said) = e.notice_refusal() {
                        // The agent's other calls used up what was left.
                        done["refused"] = json!(said);
                        done["next"] = json!(NOTICE_WAITS);
                    } else if let McpError::Held { notice, .. } = &e {
                        done["notice"] = notice.clone();
                        done["next"] = json!(NOTICE_INSTEAD);
                    } else if e.is_token_refused() {
                        // An error here would have the call sent once more,
                        // in a new session.
                        done["next"] = json!(SESSION_OVER);
                    } else {
                        return Err(e.into());
                    }
                    return Ok(done);
                }
            };
            let runs = answer["runs"].as_array();
            let Some(found) = runs.and_then(|runs| runs.iter().find(|r| r["id"] == run)) else {
                bail!(
                    "Refused: the run `{run}` is not among the newest {RUNS} here. Name its `tree` or its `lane` too."
                );
            };
            let has_ended = !found["finished_at"].is_null();
            let left = end.saturating_duration_since(Instant::now());
            let waiting = answer.get(WAITING_NOTICES).filter(|n| !n.is_null());
            if has_ended || left.is_zero() || waiting.is_some() {
                let mut done = json!({"ended": has_ended, "run": found});
                if let Some(waiting) = waiting {
                    done[WAITING_NOTICES] = waiting.clone();
                    if !has_ended {
                        done["next"] = json!(NOTICE_WAITS);
                    }
                }
                return Ok(done);
            }
            last = Some(found.clone());
            tokio::time::sleep(left.min(Duration::from_secs(LOOK_SECS))).await;
            if is_given_up() {
                return Ok(json!({"ended": false, "run": last}));
            }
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
