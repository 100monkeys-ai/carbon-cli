//! The name of a run of `carbon mcp proxy --agents`, which is part of the name
//! of each session it opens (Carbon Forge ADR-0249 D1).
//!
//! A server hands an open session over to one of the same name (carbon-scm
//! spec R8.12). So a program that is started again goes by the name of its
//! dead forerunner, and gets the places on the seat that one still holds. A
//! run that still lives is known by the lock on its file, which the operating
//! system lets go when a program ends, also when it is killed.
//!
//! A harness may start the new program while the old one is still ending. The
//! new one then has a name of its own, and looks again for dead runs once a seat
//! turns out to be full: it goes on under the name of one of them there. And a
//! harness may start two programs and use one. So one that has no session lets
//! go of its name, which the other may need, and takes one again when it opens
//! a session.
//!
//! The file is empty, and its name says nothing but the run's: no token and no
//! session is written down.

use std::cell::RefCell;
use std::fs::{File, OpenOptions};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use anyhow::{Result, anyhow};
use sha2::{Digest as _, Sha256};

/// The file of a dead run is removed when no session was opened for this long.
/// The server has ended its sessions by then.
const UNUSED: Duration = Duration::from_secs(24 * 60 * 60);

/// A dead run may still have a session open when it opened or renewed one this
/// recently: a token is renewed each hour, and a lease lasts half of one.
const MAY_BE_OPEN: Duration = Duration::from_secs(2 * 60 * 60);

/// How many dead runs are looked at, the latest first.
const MOST: usize = 4;

pub struct Run {
    pub name: String,
    /// Locked as long as the run lives. None where no file can be kept: the
    /// run then goes by a name of its own, and nobody takes it over.
    file: Option<File>,
    /// When a session was opened under this name before this run took it.
    opened: SystemTime,
    /// This run has let go of its name.
    is_let_go: bool,
    /// The folder of the runs' files, and for whom this one is.
    folder: Option<(PathBuf, String)>,
    /// The dead runs under whose names this one has sessions too.
    adopted: RefCell<Vec<Forerunner>>,
}

/// A dead run. Nobody else takes it over as long as this is held.
pub struct Forerunner {
    pub name: String,
    file: File,
    opened: SystemTime,
}

/// Some letters and digits that stand for `text`.
fn short(text: &str) -> String {
    hex::encode(&Sha256::digest(text.as_bytes())[..6])
}

impl Run {
    /// The name of the dead run for `whom` that opened a session last, or a
    /// new one. The files are in a folder of their own in `dir`.
    pub fn take(dir: Option<PathBuf>, whom: &str) -> Result<Self> {
        let whom = short(whom);
        let folder = dir
            .map(|dir| dir.join("agents"))
            .filter(|folder| std::fs::create_dir_all(folder).is_ok());
        let Some(folder) = folder else {
            return Self::unkept();
        };
        Self::named(folder, whom)
    }

    /// A run by the name of a dead one, or by a new one.
    fn named(folder: PathBuf, whom: String) -> Result<Self> {
        let run = match forerunner(&folder, &whom) {
            Some(dead) => Self {
                opened: dead.opened,
                ..Self::called(dead.name, Some(dead.file))
            },
            None => Self::begun(&folder, &whom)?,
        };
        Ok(Self {
            folder: Some((folder, whom)),
            ..run
        })
    }

    fn called(name: String, file: Option<File>) -> Self {
        Self {
            name,
            file,
            opened: SystemTime::UNIX_EPOCH,
            is_let_go: false,
            folder: None,
            adopted: RefCell::default(),
        }
    }

    /// A run by a new name, with a file where one can be made.
    fn begun(folder: &Path, whom: &str) -> Result<Self> {
        let run = Self::unkept()?;
        let path = folder.join(format!("{whom}-{}", run.name));
        let Ok(file) = File::create_new(path) else {
            return Ok(run);
        };
        // Until a session is open under it there is nothing to take over.
        let _ = file.set_modified(SystemTime::UNIX_EPOCH);
        if file.try_lock().is_err() {
            // Another program was quicker, and goes by this name now.
            return Self::unkept();
        }
        Ok(Self {
            file: Some(file),
            ..run
        })
    }

    /// A run by a new name that no file holds.
    fn unkept() -> Result<Self> {
        let mut name = [0u8; 4];
        getrandom::getrandom(&mut name).map_err(|e| anyhow!("no random name for this run: {e}"))?;
        Ok(Self::called(hex::encode(name), None))
    }

    /// Lets go of this run's name and of those it adopted, as if it had never
    /// had them. Only for a run that has no session open.
    pub fn let_go(&mut self) {
        if self.folder.is_none() {
            return;
        }
        let own = self.file.take().map(|file| (file, self.opened));
        let adopted = self.adopted.take().into_iter();
        let adopted = adopted.map(|dead| (dead.file, dead.opened));
        for (file, opened) in own.into_iter().chain(adopted) {
            let _ = file.set_modified(opened);
        }
        self.is_let_go = true;
    }

    pub fn is_let_go(&self) -> bool {
        self.is_let_go
    }

    /// Takes a name again where this run has let go of its own.
    pub fn take_again(&mut self) {
        if !self.is_let_go {
            return;
        }
        let Some((folder, whom)) = self.folder.clone() else {
            return;
        };
        if let Ok(run) = Self::named(folder, whom) {
            *self = run;
        }
    }

    /// The dead runs for the same profile that may still have a session open,
    /// the latest first.
    pub fn forerunners(&self) -> Vec<Forerunner> {
        let Some((folder, whom)) = &self.folder else {
            return Vec::new();
        };
        let now = SystemTime::now();
        let may_be_open = |opened: SystemTime| {
            let age = now.duration_since(opened);
            age.map_or(true, |age| age < MAY_BE_OPEN)
        };
        let dead = dead_runs(folder, whom).into_iter().rev();
        dead.filter(|(opened, ..)| may_be_open(*opened))
            .map(|(_, dead, _)| dead)
            .take(MOST)
            .collect()
    }

    /// This run has a session under the name of `dead` from now on, so nobody
    /// else may take that name.
    pub fn adopt(&self, dead: Forerunner) {
        let _ = dead.file.set_modified(SystemTime::now());
        self.adopted.borrow_mut().push(dead);
    }

    /// The names of the dead runs this one has sessions under.
    pub fn adopted(&self) -> Vec<String> {
        let adopted = self.adopted.borrow();
        adopted.iter().map(|dead| dead.name.clone()).collect()
    }

    /// What the run `other` called the session that this one calls `session`:
    /// the same but for the run's name, so that it is of the same agent.
    pub fn session_under(&self, other: &str, session: &str) -> String {
        session.replacen(&self.name, other, 1)
    }

    /// The name of a helper's session, by what tells the helper from others. A
    /// helper that outlives this run gets the same one from the next.
    pub fn helper(&self, helper: &str) -> String {
        format!("helper-{}-{}", self.name, short(helper))
    }

    /// The name of the session of a main agent that is not the run's first,
    /// where one program serves several sessions of a harness.
    pub fn other_main(&self, agent: &str) -> String {
        format!("main-{}-{}", self.name, short(agent))
    }

    /// A session was opened under this name.
    pub fn has_opened(&self) {
        let adopted = self.adopted.borrow();
        let adopted = adopted.iter().map(|dead| &dead.file);
        for file in self.file.iter().chain(adopted) {
            let _ = file.set_modified(SystemTime::now());
        }
    }
}

/// The dead runs for `whom`, each with its file and when it opened a session
/// last, the latest at the end.
fn dead_runs(folder: &Path, whom: &str) -> Vec<(SystemTime, Forerunner, PathBuf)> {
    let mut dead = Vec::new();
    let Ok(entries) = std::fs::read_dir(folder) else {
        return dead;
    };
    for entry in entries.flatten() {
        let file_name = entry.file_name();
        let name = file_name
            .to_str()
            .and_then(|name| name.strip_prefix(whom)?.strip_prefix('-'))
            .filter(|name| name.len() == 8 && name.bytes().all(|b| b.is_ascii_hexdigit()));
        let (Some(name), Ok(file)) = (name, OpenOptions::new().write(true).open(entry.path()))
        else {
            continue;
        };
        if file.try_lock().is_err() {
            continue;
        }
        let opened = file.metadata().and_then(|m| m.modified());
        let opened = opened.unwrap_or(SystemTime::UNIX_EPOCH);
        let name = name.to_ascii_lowercase();
        let run = Forerunner { name, file, opened };
        dead.push((opened, run, entry.path()));
    }
    dead.sort_by_key(|(opened, ..)| *opened);
    dead
}

/// The dead run for `whom` that opened a session last. The files of those
/// that are long dead are removed.
fn forerunner(folder: &Path, whom: &str) -> Option<Forerunner> {
    let mut dead = dead_runs(folder, whom);
    let (_, latest, _) = dead.pop()?;
    let now = SystemTime::now();
    for (opened, _held, path) in dead {
        if now.duration_since(opened).is_ok_and(|age| age > UNUSED) {
            let _ = std::fs::remove_file(path);
        }
    }
    Some(latest)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_dead_run_is_taken_over_once_and_a_living_one_never() {
        let dir = tempfile::tempdir().unwrap();
        let take = |whom: &str| Run::take(Some(dir.path().to_path_buf()), whom).unwrap();
        let first = take("lead");
        first.has_opened();
        let second = take("lead");
        assert_ne!(first.name, second.name);
        let (held, later) = (first.name.clone(), second.name.clone());
        drop((first, second));

        assert_ne!(take("hand").name, held);
        // The one that opened a session comes first, whichever began later.
        let third = take("lead");
        assert_eq!(third.name, held);
        // The other one never did, so nothing is left of it to take over.
        let fourth = take("lead");
        assert_ne!(fourth.name, held);
        assert_ne!(fourth.name, later);
    }

    #[test]
    fn a_run_finds_one_that_died_after_it_began_and_none_that_lives() {
        let dir = tempfile::tempdir().unwrap();
        let take = |whom: &str| Run::take(Some(dir.path().to_path_buf()), whom).unwrap();
        let (old, new, other) = (take("lead"), take("lead"), take("hand"));
        old.has_opened();
        assert!(new.forerunners().is_empty());
        let (name, session) = (old.name.clone(), old.helper("a1"));
        drop(old);

        assert!(other.forerunners().is_empty());
        let dead = new.forerunners().pop().unwrap();
        assert_eq!(dead.name, name);
        assert_eq!(new.session_under(&name, &new.helper("a1")), session);
        assert_ne!(new.session_under(&name, &new.helper("a2")), session);
        new.adopt(dead);
        assert_eq!(new.adopted(), std::slice::from_ref(&name));
        // It is held now, so the next program gets another name.
        assert_ne!(take("lead").name, name);
    }

    #[test]
    fn a_name_that_is_let_go_is_free_until_it_is_taken_again() {
        let dir = tempfile::tempdir().unwrap();
        let take = |whom: &str| Run::take(Some(dir.path().to_path_buf()), whom).unwrap();
        let (old, used) = (take("lead"), take("lead"));
        old.has_opened();
        let name = old.name.clone();
        drop(old);
        let mut idle = take("lead");
        assert_eq!(idle.name, name);
        idle.has_opened();
        assert!(used.forerunners().is_empty());

        idle.let_go();
        let dead = used.forerunners().pop().unwrap();
        assert_eq!(dead.name, name);
        used.adopt(dead);
        idle.take_again();
        assert!(!idle.is_let_go());
        assert_ne!(idle.name, name);
        assert_ne!(idle.name, used.name);
    }

    #[test]
    fn a_run_without_a_folder_has_a_name_of_its_own() {
        let (one, other) = (Run::take(None, "lead"), Run::take(None, "lead"));
        assert_ne!(one.unwrap().name, other.unwrap().name);
    }
}
