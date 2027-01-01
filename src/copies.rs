//! When the copies of code that agents made are deleted (Carbon Forge ADR-0249
//! D5, Updates of 2026-12-30 and 2026-12-31).
//!
//! A copy notes in its marker the agent that made it and the running program it
//! was made through. It goes when the agent ends. When only the program ends,
//! the harness may start another one and its agents go on: each then takes its
//! copies over with its first call there. What nobody took over in ten minutes
//! is deleted by any program that runs on the folder, or by a person by hand.
//!
//! Several programs can share one folder for copies. Each holds the lock on a
//! file of its own there, which the operating system lets go when the program
//! ends, also when it is killed. A name or the number of a process would not
//! do: both are used again. The file is empty while the program runs, and then
//! holds the time of its end, in seconds since 1970. A program that was killed
//! wrote none, so whoever finds it first writes the time it did.
//!
//! A folder without a marker, and a copy that notes no owner, are never touched
//! here.

use std::collections::{HashMap, HashSet};
use std::fs::{File, OpenOptions};
use std::io::{self, Read as _, Seek as _, Write as _};
use std::path::{Path, PathBuf};

use crate::marker::{self, Marker, Owner};
use crate::oauth::now;

/// Where the programs keep their files, in the folder for copies.
const PROGRAMS: &str = ".carbon-programs";

/// How the name of a copy begins while it is being deleted.
const GOING: &str = ".carbon-going-";

/// How often a program tries to get a file of its own.
const TRIES: usize = 3;

/// How long after the end of their program copies wait for their agents, in
/// seconds.
const KEPT: i64 = 600;

/// A running program that writes copies into a folder.
pub struct Program {
    id: String,
    path: PathBuf,
    /// Locked as long as the program runs.
    file: File,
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
        // it was locked, and removed it or noted an end there.
        if file.try_lock().is_err() || !path.exists() || file.set_len(0).is_err() {
            let _ = std::fs::remove_file(&path);
            return None;
        }
        Some(Self { id, path, file })
    }

    /// Whether its file is still there. A person may have removed the folder.
    pub fn is_noted(&self) -> bool {
        self.path.exists()
    }

    /// What a copy notes that `agent` makes through this program, in the
    /// harness's `session`.
    pub fn owner(&self, session: &str, agent: &str) -> Owner {
        Owner {
            program: self.id.clone(),
            session: session.to_string(),
            agent: agent.to_string(),
        }
    }

    /// Deletes the copies made through this program.
    pub fn clear(&self, folder: &Path) -> Cleared {
        clear(folder, |_, owner| owner.program == self.id)
    }

    /// Notes the time at which this program ends. Its copies stay for the next
    /// one; where it has none, nothing is kept of it.
    pub fn end(mut self, folder: &Path) {
        let has_copies = owned(folder).iter().any(|(_, o)| o.program == self.id);
        if has_copies {
            // Where this fails, whoever finds the file notes the time.
            let _ = note_end(&mut self.file, now());
        } else {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

/// Writes the time of a program's end into its file.
fn note_end(file: &mut File, at: i64) -> io::Result<()> {
    file.set_len(0)?;
    file.rewind()?;
    file.write_all(at.to_string().as_bytes())
}

/// The time of a program's end, by its file. None where none was noted.
fn noted_end(file: &mut File) -> Option<i64> {
    let mut text = String::new();
    file.rewind().ok()?;
    file.read_to_string(&mut text).ok()?;
    text.trim().parse().ok()
}

/// The files of the programs in `folder`, by their names.
fn programs(folder: &Path) -> Vec<(String, PathBuf)> {
    let programs = folder.join(PROGRAMS);
    if !is_dir(&programs) {
        return Vec::new();
    }
    let entries = std::fs::read_dir(&programs).into_iter().flatten().flatten();
    entries
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_file()))
        .filter_map(|entry| Some((entry.file_name().to_str()?.to_string(), entry.path())))
        .collect()
}

/// The file at `path`, locked, where its program no longer runs. As long as it
/// is held, nobody else deletes that program's copies or takes them over.
fn of_a_dead_one(path: &Path) -> Option<File> {
    let file = OpenOptions::new().read(true).write(true).open(path).ok()?;
    file.try_lock().is_ok().then_some(file)
}

/// The copies in `folder` that say whose they are, by their names.
fn owned(folder: &Path) -> Vec<(String, Owner)> {
    let entries = std::fs::read_dir(folder).into_iter().flatten().flatten();
    entries
        .filter_map(|entry| {
            let owner = at(&entry.path())?.owner?;
            Some((entry.file_name().to_str()?.to_string(), owner))
        })
        .collect()
}

/// Whose copies each program left that no longer runs, but for the programs
/// that are `known`.
pub fn left_over(folder: &Path, known: &HashSet<String>) -> HashMap<String, Vec<Owner>> {
    let mut left: HashMap<String, Vec<Owner>> = programs(folder)
        .into_iter()
        .filter(|(id, path)| !known.contains(id) && of_a_dead_one(path).is_some())
        .map(|(id, _)| (id, Vec::new()))
        .collect();
    if left.is_empty() {
        return left;
    }
    for (_, owner) in owned(folder) {
        if let Some(owners) = left.get_mut(&owner.program) {
            owners.push(owner);
        }
    }
    left
}

/// Makes the copies that the agent of `to` made through the dead `program`
/// copies made through that of `to`, unless it comes too late. Answers whether
/// that is settled; otherwise it is to be tried again.
pub fn take_over(folder: &Path, program: &str, to: &Owner) -> bool {
    let path = folder.join(PROGRAMS).join(program);
    let Some(mut file) = of_a_dead_one(&path) else {
        // Another program may look at it just now.
        return !path.exists();
    };
    if noted_end(&mut file).is_some_and(|at| now() - at >= KEPT) {
        return true;
    }
    give(folder, |o| o.program == program && o.is_same_agent(to), to)
}

/// Notes `to` as the owner of the copies that are meant. Answers whether each
/// of them says so now.
pub fn give(folder: &Path, is_meant: impl Fn(&Owner) -> bool, to: &Owner) -> bool {
    let mut is_done = true;
    for (name, owner) in owned(folder) {
        if name.starts_with(GOING) || !is_meant(&owner) {
            continue;
        }
        let place = folder.join(name);
        if let Some(mut marker) = at(&place) {
            marker.owner = Some(to.clone());
            is_done &= marker::write(&place, &marker).is_ok();
        }
    }
    is_done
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

/// Deletes the copies in `folder` whose program ended long enough ago. Where
/// one has ended and noted no time, notes it.
pub fn clear_left_over(folder: &Path) -> Cleared {
    let mut all = Cleared::default();
    for (id, path) in programs(folder) {
        let Some(mut file) = of_a_dead_one(&path) else {
            continue;
        };
        // A time still to come is from a clock that was wrong.
        let Some(ended) = noted_end(&mut file).filter(|at| *at <= now()) else {
            let _ = note_end(&mut file, now());
            continue;
        };
        if now() - ended < KEPT {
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
            "path_prefix": null, "for_agents": true, "owner": program.owner("s-1", "helper-1"),
            "entries": {}
        }))
        .unwrap();
        let going = folder.join(format!("{GOING}x-0"));
        std::fs::create_dir(&going).unwrap();
        std::fs::write(going.join("code.txt"), "code").unwrap();
        marker::write(&going, &marker).unwrap();

        clear_left_over(folder);
        assert!(program.is_noted() && going.join("code.txt").exists());

        // One that was killed has said nothing. Whoever finds it first notes the
        // time, and its copies are kept from then on.
        let file = folder.join(PROGRAMS).join(&program.id);
        drop(program);
        clear_left_over(folder);
        assert!(going.join("code.txt").exists());
        assert!(!std::fs::read_to_string(&file).unwrap().is_empty());

        std::fs::write(&file, "1").unwrap();
        let cleared = clear_left_over(folder);
        assert!(cleared.failed.is_empty(), "{cleared:?}");
        assert!(!going.exists());
        // Nothing is kept of a program that has ended.
        let programs = std::fs::read_dir(folder.join(PROGRAMS)).unwrap();
        assert_eq!(programs.count(), 0);
    }
}
