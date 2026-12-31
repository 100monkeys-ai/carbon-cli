//! When the copies of code that agents made are deleted (Carbon Forge ADR-0249
//! D5, Update of 2026-12-30).
//!
//! A copy notes in its marker the agent that made it and the running program it
//! was made through. It goes when either ends. A program that was killed deletes
//! nothing any more, so the next one does it, or a person by hand.
//!
//! Several programs can share one folder for copies. Each holds the lock on a
//! file of its own there, which the operating system lets go when the program
//! ends, also when it is killed. A name or the number of a process would not
//! do: both are used again. The file is empty.
//!
//! A folder without a marker, and a copy that notes no owner, are never touched
//! here.

use std::fs::{File, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};

use crate::marker::{self, Marker, Owner};

/// Where the programs keep their files, in the folder for copies.
const PROGRAMS: &str = ".carbon-programs";

/// How the name of a copy begins while it is being deleted.
const GOING: &str = ".carbon-going-";

/// How often a program tries to get a file of its own.
const TRIES: usize = 3;

/// A running program that writes copies into a folder.
pub struct Program {
    id: String,
    path: PathBuf,
    /// Locked as long as the program runs.
    _file: File,
}

/// What was deleted, by the copies' names, and what could not be, or not whole.
#[derive(Debug, Default)]
pub struct Cleared {
    pub deleted: Vec<String>,
    pub failed: Vec<String>,
}

fn is_dir(path: &Path) -> bool {
    path.symlink_metadata().is_ok_and(|m| m.is_dir())
}

/// Sixteen random letters and digits.
fn random() -> Option<String> {
    let mut bytes = [0u8; 8];
    getrandom::getrandom(&mut bytes).ok()?;
    Some(hex::encode(bytes))
}

impl Program {
    /// Notes this program in `folder`. None where no file can be locked there:
    /// its copies then note no owner, and stay until somebody discards them.
    pub fn begin(folder: &Path) -> Option<Self> {
        (0..TRIES).find_map(|_| Self::noted(folder))
    }

    fn noted(folder: &Path) -> Option<Self> {
        let programs = folder.join(PROGRAMS);
        std::fs::create_dir_all(&programs).ok()?;
        if !is_dir(&programs) {
            return None;
        }
        let id = random()?;
        let path = programs.join(&id);
        let file = File::create_new(&path).ok()?;
        // Another program may have taken the file for that of a dead one before
        // it was locked. It has removed it by the time it lets the lock go.
        if file.try_lock().is_err() || !path.exists() {
            let _ = std::fs::remove_file(&path);
            return None;
        }
        Some(Self {
            id,
            path,
            _file: file,
        })
    }

    /// Whether its file is still there. A person may have removed the folder.
    pub fn is_noted(&self) -> bool {
        self.path.exists()
    }

    /// What a copy notes that `agent` makes through this program.
    pub fn owner(&self, agent: &str) -> Owner {
        Owner {
            program: self.id.clone(),
            agent: agent.to_string(),
        }
    }

    /// Deletes the copies made through this program, which ends.
    pub fn end(self, folder: &Path) -> Cleared {
        let cleared = clear(folder, |_, owner| owner.program == self.id);
        if cleared.failed.is_empty() {
            let _ = std::fs::remove_file(&self.path);
        }
        cleared
    }
}

/// The marker of the copy at `place`, where `materialize` wrote it for agents.
pub fn at(place: &Path) -> Option<Marker> {
    let mark = place.join(marker::DIR);
    let is_marked = mark
        .join(marker::FILE)
        .symlink_metadata()
        .is_ok_and(|m| m.is_file());
    if !(is_dir(place) && is_dir(&mark) && is_marked) {
        return None;
    }
    marker::at(place).filter(|m| m.for_agents)
}

/// Deletes the copies in `folder` that are meant, by their name and owner.
pub fn clear(folder: &Path, is_meant: impl Fn(&str, &Owner) -> bool) -> Cleared {
    let mut cleared = Cleared::default();
    let Ok(entries) = std::fs::read_dir(folder) else {
        cleared.failed.push(folder.display().to_string());
        return cleared;
    };
    for entry in entries.flatten() {
        let (place, name) = (entry.path(), entry.file_name());
        let Some(name) = name.to_str() else {
            continue;
        };
        let is_it = |place: &Path| {
            let owner = at(place).and_then(|marker| marker.owner);
            owner.is_some_and(|owner| is_meant(name, &owner))
        };
        if !is_it(&place) {
            continue;
        }
        // What an earlier deletion left has its name already.
        let is_rest = name.starts_with(GOING);
        let going = if is_rest {
            Ok(Some(place))
        } else {
            set_aside(&place, name, is_it)
        };
        match going {
            Ok(Some(going)) => {
                if !is_rest {
                    cleared.deleted.push(name.to_string());
                }
                if delete(&going).is_err() {
                    cleared.failed.push(name.to_string());
                }
            }
            Ok(None) => {}
            Err(_) => cleared.failed.push(name.to_string()),
        }
    }
    cleared
}

/// Deletes the copies in `folder` whose program no longer runs.
pub fn clear_left_over(folder: &Path) -> Cleared {
    let mut all = Cleared::default();
    let programs = folder.join(PROGRAMS);
    if !is_dir(&programs) {
        return all;
    }
    let Ok(entries) = std::fs::read_dir(&programs) else {
        return all;
    };
    for entry in entries.flatten() {
        let (path, id) = (entry.path(), entry.file_name());
        let Some(id) = id.to_str() else {
            continue;
        };
        if !entry.file_type().is_ok_and(|kind| kind.is_file()) {
            continue;
        }
        // Held until its copies are gone, so that nobody else deletes them too.
        let Ok(file) = OpenOptions::new().write(true).open(&path) else {
            continue;
        };
        if file.try_lock().is_err() {
            continue;
        }
        let cleared = clear(folder, |_, owner| owner.program == id);
        if cleared.failed.is_empty() {
            let _ = std::fs::remove_file(&path);
        }
        all.deleted.extend(cleared.deleted);
        all.failed.extend(cleared.failed);
    }
    all.deleted.sort();
    all
}

/// Takes the copy at `place` out of the way in one step, so that its name is
/// free and nobody finds half of it. None where another copy has taken the name
/// since it was looked at: that one stays.
fn set_aside(
    place: &Path,
    name: &str,
    is_it: impl Fn(&Path) -> bool,
) -> io::Result<Option<PathBuf>> {
    let random = random().ok_or_else(|| io::Error::other("no random name"))?;
    let going = place.with_file_name(format!("{GOING}{name}-{random}"));
    std::fs::rename(place, &going)?;
    if is_it(&going) {
        return Ok(Some(going));
    }
    std::fs::rename(&going, place)?;
    Ok(None)
}

/// Deletes the copy at `place`, its marker last: when this is cut off, what is
/// left still says whose it is, and the next one goes on.
fn delete(place: &Path) -> io::Result<()> {
    delete_but(place, marker::DIR)?;
    delete_but(&place.join(marker::DIR), marker::FILE)?;
    std::fs::remove_dir_all(place)
}

/// Deletes all that is in `folder` but what is named `kept`.
fn delete_but(folder: &Path, kept: &str) -> io::Result<()> {
    for entry in std::fs::read_dir(folder)? {
        let entry = entry?;
        if entry.file_name() == kept {
            continue;
        }
        if entry.file_type()?.is_dir() {
            std::fs::remove_dir_all(entry.path())?;
        } else {
            std::fs::remove_file(entry.path())?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_deletion_that_was_cut_off_is_finished_once_its_program_has_ended() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path();
        let program = Program::begin(folder).unwrap();
        let marker: Marker = serde_json::from_value(serde_json::json!({
            "format": marker::FORMAT, "workspace": "ws", "tree": "repos/app", "tree_id": null,
            "lane": null, "revision_id": 1, "snapshot": null, "partial": false,
            "path_prefix": null, "for_agents": true, "owner": program.owner("helper-1"),
            "entries": {}
        }))
        .unwrap();
        let going = folder.join(format!("{GOING}x-0"));
        std::fs::create_dir(&going).unwrap();
        std::fs::write(going.join("code.txt"), "code").unwrap();
        marker::write(&going, &marker).unwrap();

        clear_left_over(folder);
        assert!(program.is_noted() && going.join("code.txt").exists());

        drop(program);
        let cleared = clear_left_over(folder);
        assert!(cleared.failed.is_empty(), "{cleared:?}");
        assert!(!going.exists());
        // Nothing is kept of a program that has ended.
        let programs = std::fs::read_dir(folder.join(PROGRAMS)).unwrap();
        assert_eq!(programs.count(), 0);
    }
}
