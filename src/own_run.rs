//! The name of a run of `carbon mcp proxy --agents`, which is part of the name
//! of each session it opens (Carbon Forge ADR-0249 D1).
//!
//! A server hands an open session over to one of the same name (carbon-scm
//! spec R8.12). So a program that is started again goes by the name of its
//! dead forerunner, and gets the places on the seat that one still holds. A
//! run that still lives is known by the lock on its file, which the operating
//! system lets go when a program ends, also when it is killed.
//!
//! The file is empty, and its name says nothing but the run's: no token and no
//! session is written down.

use std::fs::{File, OpenOptions};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use anyhow::{Result, anyhow};
use sha2::{Digest as _, Sha256};

/// The file of a dead run is removed when no session was opened for this long.
/// The server has ended its sessions by then.
const UNUSED: Duration = Duration::from_secs(24 * 60 * 60);

pub struct Run {
    pub name: String,
    /// Locked as long as the run lives. None where no file can be kept: the
    /// run then goes by a name of its own, and nobody takes it over.
    file: Option<File>,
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
        if let Some(forerunner) = forerunner(&folder, &whom) {
            return Ok(forerunner);
        }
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
        Ok(Self {
            name: hex::encode(name),
            file: None,
        })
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
        if let Some(file) = &self.file {
            let _ = file.set_modified(SystemTime::now());
        }
    }
}

/// The dead run for `whom` that opened a session last. The files of those
/// that are long dead are removed.
fn forerunner(folder: &Path, whom: &str) -> Option<Run> {
    let mut dead = Vec::new();
    for entry in std::fs::read_dir(folder).ok()?.flatten() {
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
        dead.push((opened, name.to_ascii_lowercase(), file, entry.path()));
    }
    dead.sort_by_key(|(opened, ..)| *opened);
    let (_, name, file, _) = dead.pop()?;
    let now = SystemTime::now();
    for (opened, _, _held, path) in dead {
        if now.duration_since(opened).is_ok_and(|age| age > UNUSED) {
            let _ = std::fs::remove_file(path);
        }
    }
    Some(Run {
        name,
        file: Some(file),
    })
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
    fn a_run_without_a_folder_has_a_name_of_its_own() {
        let (one, other) = (Run::take(None, "lead"), Run::take(None, "lead"));
        assert_ne!(one.unwrap().name, other.unwrap().name);
    }
}
