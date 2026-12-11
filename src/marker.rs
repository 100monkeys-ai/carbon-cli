//! The materialize marker (carbon-scm ADR-0006 D2): what `carbon materialize`
//! read, entry by entry, so that `carbon patch` can tell the server which
//! version of an entry a whole-entry upload replaces (`expected_entries`,
//! ADR-0006 D1). A copy read before another lane landed is then refused as
//! stale instead of silently reverting that lane's change.
//!
//! The marker is not a checkout: nothing diffs the directory or syncs it.
//! It only remembers what was read, and what this CLI wrote since.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

/// The marker's folder inside a materialized directory.
pub const DIR: &str = ".carbon";
/// The marker's file inside [`DIR`].
pub const FILE: &str = "materialized.json";
/// The marker's format name.
pub const FORMAT: &str = "carbon-materialized/1";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Marker {
    pub format: String,
    /// The workspace the tree was read in, as the session named it.
    pub workspace: String,
    /// The tree's path, as the record names it.
    pub tree: Option<String>,
    pub tree_id: Option<String>,
    /// The lane read through, when one was.
    pub lane: Option<String>,
    /// The trunk revision read.
    pub revision_id: Option<serde_json::Value>,
    /// The snapshot or cut read, when one was named.
    pub snapshot: Option<String>,
    /// True when a path prefix filtered what was read.
    pub partial: bool,
    pub path_prefix: Option<String>,
    /// Entry path to the SHA-256 of its bytes as read (or as this CLI last wrote it).
    pub entries: BTreeMap<String, String>,
}

/// What the marker says about an entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Expected {
    /// The entry held these bytes.
    Hash(String),
    /// The entry was absent.
    Absent,
    /// The marker cannot say (a partial read that did not cover the path).
    Unknown,
}

impl Marker {
    /// True when this marker describes `tree` (a path or id) in `workspace`.
    pub fn describes(&self, workspace: &str, tree: &str) -> bool {
        self.workspace == workspace
            && (self.tree.as_deref() == Some(tree) || self.tree_id.as_deref() == Some(tree))
    }

    pub fn expected(&self, entry: &str) -> Expected {
        if let Some(h) = self.entries.get(entry) {
            return Expected::Hash(h.clone());
        }
        if !self.partial {
            return Expected::Absent;
        }
        match &self.path_prefix {
            Some(p) if covers(p, entry) => Expected::Absent,
            _ => Expected::Unknown,
        }
    }

    /// Record a write this CLI made: `Some(hash)` sets the entry, `None` drops it.
    pub fn record(&mut self, entry: &str, hash: Option<&str>) {
        match hash {
            Some(h) => {
                self.entries
                    .insert(entry.to_string(), h.to_ascii_lowercase());
            }
            None => {
                self.entries.remove(entry);
            }
        }
    }

    /// Record a move this CLI made.
    pub fn record_move(&mut self, from: &str, to: &str) {
        if let Some(h) = self.entries.remove(from) {
            self.entries.insert(to.to_string(), h);
        }
    }
}

fn covers(prefix: &str, entry: &str) -> bool {
    let p = prefix.trim_end_matches('/');
    p.is_empty() || entry == p || entry.starts_with(&format!("{p}/"))
}

/// True when an entry path lies inside the marker's folder.
pub fn is_marker_path(entry: &str) -> bool {
    entry == DIR || entry.starts_with(&format!("{DIR}/"))
}

/// Write the marker into `root`.
pub fn write(root: &Path, marker: &Marker) -> Result<()> {
    let dir = root.join(DIR);
    std::fs::create_dir_all(&dir).with_context(|| format!("cannot create {}", dir.display()))?;
    std::fs::write(dir.join(".gitignore"), "*\n")?;
    let mut text = serde_json::to_string_pretty(marker)?;
    text.push('\n');
    let file = dir.join(FILE);
    // Written over a read-only copy too: the marker is this CLI's, not the tree's.
    if file.exists() {
        let mut perm = std::fs::metadata(&file)?.permissions();
        #[allow(clippy::permissions_set_readonly_false)]
        perm.set_readonly(false);
        let _ = std::fs::set_permissions(&file, perm);
    }
    std::fs::write(&file, text).with_context(|| format!("cannot write {}", file.display()))?;
    Ok(())
}

/// The nearest marker at or above `start` (a file or a directory): its root
/// and contents. A marker that does not parse is ignored.
pub fn find(start: &Path) -> Option<(PathBuf, Marker)> {
    let abs = std::path::absolute(start).ok()?;
    let mut dir = if abs.is_dir() {
        abs
    } else {
        abs.parent()?.to_path_buf()
    };
    loop {
        let f = dir.join(DIR).join(FILE);
        if f.is_file() {
            let text = std::fs::read_to_string(&f).ok()?;
            let m: Marker = serde_json::from_str(&text).ok()?;
            return (m.format == FORMAT).then_some((dir, m));
        }
        dir = dir.parent()?.to_path_buf();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn marker(partial: bool, prefix: Option<&str>) -> Marker {
        Marker {
            format: FORMAT.into(),
            workspace: "ws".into(),
            tree: Some("repos/app".into()),
            tree_id: Some("t1".into()),
            lane: None,
            revision_id: Some(serde_json::json!(7)),
            snapshot: None,
            partial,
            path_prefix: prefix.map(str::to_owned),
            entries: BTreeMap::from([("src/a.rs".to_string(), "aa".repeat(32))]),
        }
    }

    #[test]
    fn expected_hashes() {
        let m = marker(false, None);
        assert_eq!(m.expected("src/a.rs"), Expected::Hash("aa".repeat(32)));
        assert_eq!(m.expected("src/new.rs"), Expected::Absent);
        let p = marker(true, Some("src"));
        assert_eq!(p.expected("src/new.rs"), Expected::Absent);
        assert_eq!(p.expected("docs/x.md"), Expected::Unknown);
        assert!(m.describes("ws", "repos/app") && m.describes("ws", "t1"));
        assert!(!m.describes("other", "repos/app"));
    }

    #[test]
    fn records_writes_and_round_trips() {
        let tmp = tempfile::tempdir().unwrap();
        let mut m = marker(false, None);
        m.record("src/b.rs", Some(&"BB".repeat(32)));
        m.record_move("src/a.rs", "src/c.rs");
        m.record("src/b.rs", None);
        write(tmp.path(), &m).unwrap();
        std::fs::create_dir_all(tmp.path().join("src/deep")).unwrap();
        let (root, back) = find(&tmp.path().join("src/deep")).unwrap();
        assert_eq!(root, std::path::absolute(tmp.path()).unwrap());
        assert_eq!(back, m);
        assert_eq!(back.expected("src/c.rs"), Expected::Hash("aa".repeat(32)));
        assert_eq!(back.expected("src/a.rs"), Expected::Absent);
        assert!(is_marker_path(".carbon/materialized.json") && !is_marker_path(".carbonrc"));
    }
}
