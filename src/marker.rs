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
    /// The number of the release read, when one was. It names no revision:
    /// what it holds may be in none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub release: Option<u32>,
    /// True when a path prefix filtered what was read.
    pub partial: bool,
    pub path_prefix: Option<String>,
    /// The perspective read through, when one was (carbon-scm ITEM-2). Its
    /// entries sit at the perspective's paths, not the tree's, so the marker
    /// gives no base for any entry.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub perspective: Option<String>,
    /// The lane checkpoint read through, when one was (carbon-scm ADR-0014
    /// D4). Each entry's hash is the bytes as of that checkpoint, so a patch
    /// of an entry a later lane row changed is refused by its expected base.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub through: Option<String>,
    /// On a lane: the composition hash read (Carbon SCM R5.35), which
    /// `carbon lane land` sends as `expected_composition_hash`, so that only
    /// the composition this copy holds lands (carbon-scm ADR-0006 D8).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub composition_hash: Option<String>,
    /// The digest of the whole manifest read, when the whole tree was read
    /// and verified against it: what `carbon lane land` compares the landed
    /// tree with.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub manifest_sha256: Option<String>,
    /// The copy was written for the agents of a harness, which may delete it
    /// (Carbon Forge ADR-0249 D5).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub for_agents: bool,
    /// Whose the copy is, where it is deleted when they end
    /// ([`crate::copies`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner: Option<Owner>,
    /// Entry path to the SHA-256 of its bytes as read (or as this CLI last wrote it).
    pub entries: BTreeMap<String, String>,
    /// Entry path to the submodule link (mode 160000) read there, or written
    /// by this CLI since (ADR-0197 O3). A link has no bytes to hash, so it is
    /// kept apart from `entries`; a path is in at most one of the two.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub submodules: BTreeMap<String, Submodule>,
}

/// The agent that made a copy, and the running program it was made through.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Owner {
    /// The program, by the name of its file in the folder for copies.
    pub program: String,
    /// The harness's own session, by which its next program knows the agent as
    /// one of the same run. Empty in a copy of an older program.
    #[serde(default)]
    pub session: String,
    /// The agent, by what tells it from the others of its harness.
    pub agent: String,
}

impl Owner {
    /// Whether both are one agent of one run, through whichever program.
    pub fn is_same_agent(&self, other: &Self) -> bool {
        self.session == other.session && self.agent == other.agent
    }

    /// Whether both are one agent through one program. The harness names
    /// another session once a person clears the chat.
    pub fn is_same_here(&self, other: &Self) -> bool {
        self.program == other.program && self.agent == other.agent
    }
}

/// A submodule link as the marker remembers it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Submodule {
    /// The commit the link names, when it is known (the server answers none
    /// for a link this CLI wrote by reference).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commit: Option<String>,
    /// `tree:<workspace>/<tree>@<cut>`, when the link references a tree.
    #[serde(default, rename = "ref", skip_serializing_if = "Option::is_none")]
    pub reference: Option<String>,
}

/// What the marker says about an entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Expected {
    /// The entry held these bytes.
    Hash(String),
    /// The entry was absent.
    Absent,
    /// The entry was a submodule link. The server's view holds no hash for a
    /// link, so `expected_entries` names it as null, as it names an absence.
    Link,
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
        if self.perspective.is_some() {
            return Expected::Unknown;
        }
        if let Some(h) = self.entries.get(entry) {
            return Expected::Hash(h.clone());
        }
        if self.submodules.contains_key(entry) {
            return Expected::Link;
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
        self.submodules.remove(entry);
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

    /// Record a submodule link this CLI wrote at `entry`.
    pub fn record_submodule(&mut self, entry: &str, commit: Option<&str>, reference: Option<&str>) {
        self.entries.remove(entry);
        self.submodules.insert(
            entry.to_string(),
            Submodule {
                commit: commit.map(str::to_ascii_lowercase),
                reference: reference.map(str::to_owned),
            },
        );
    }

    /// Record a move this CLI made.
    pub fn record_move(&mut self, from: &str, to: &str) {
        if let Some(h) = self.entries.remove(from) {
            self.submodules.remove(to);
            self.entries.insert(to.to_string(), h);
        } else if let Some(link) = self.submodules.remove(from) {
            self.entries.remove(to);
            self.submodules.insert(to.to_string(), link);
        }
    }
}

fn covers(prefix: &str, entry: &str) -> bool {
    let p = prefix.trim_end_matches('/');
    p.is_empty() || entry == p || entry.starts_with(&format!("{p}/"))
}

/// The marker's own path in a materialized directory.
pub fn marker_path() -> String {
    format!("{DIR}/{FILE}")
}

/// True when an entry path is the marker's own file. Only that exact path is
/// the CLI's: a tree may hold `.carbon/` content of its own, such as the
/// Carbon pipelines at `.carbon/pipelines/*.yaml` (zaru ITEM-914), and those
/// entries are read, recorded and uploaded like any other.
pub fn is_marker_path(entry: &str) -> bool {
    entry == marker_path()
}

/// The `.gitignore` the marker writes when the folder is wholly its own.
const OWN_GITIGNORE: &str = "*\n";

impl Marker {
    /// True when the tree holds nothing under the marker's folder, so the
    /// folder is the CLI's alone.
    pub fn owns_folder(&self) -> bool {
        let prefix = format!("{DIR}/");
        !self
            .entries
            .keys()
            .chain(self.submodules.keys())
            .any(|p| p.starts_with(&prefix))
    }
}

/// Write the marker into `root`. When the tree holds nothing under `.carbon/`
/// the folder is the marker's, and a `.gitignore` keeps it out of git; when
/// the tree has files there of its own, only the marker file is written, so
/// git still sees the tree's files (and a `.gitignore` the marker wrote
/// earlier is taken back).
pub fn write(root: &Path, marker: &Marker) -> Result<()> {
    let dir = root.join(DIR);
    // zaru ITEM-1868: never through a link, which a tree may hold at
    // `.carbon` or at the marker's files, so nothing lands outside the copy.
    if !folder_is_ours(root) {
        anyhow::bail!(
            "{} is not a directory of this copy (a link or a file), so no marker is written there",
            dir.display()
        );
    }
    std::fs::create_dir_all(&dir).with_context(|| format!("cannot create {}", dir.display()))?;
    let ignore = dir.join(".gitignore");
    let file = dir.join(FILE);
    // A link is refused only where the marker writes: its own file always,
    // `.gitignore` when the folder is the marker's alone. A `.gitignore`
    // link beside the tree's own files there is left as it is.
    if is_link(&file) || (marker.owns_folder() && is_link(&ignore)) {
        anyhow::bail!(
            "{} holds a link where the marker writes, so the marker does not write through it",
            dir.display()
        );
    }
    if marker.owns_folder() {
        std::fs::write(&ignore, OWN_GITIGNORE)?;
    } else if !marker.entries.contains_key(&format!("{DIR}/.gitignore"))
        && !is_link(&ignore)
        && std::fs::read_to_string(&ignore).is_ok_and(|t| t == OWN_GITIGNORE)
    {
        std::fs::remove_file(&ignore)
            .with_context(|| format!("cannot remove {}", ignore.display()))?;
    }
    let mut text = serde_json::to_string_pretty(marker)?;
    text.push('\n');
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

/// Whether `path` is a symbolic link (not followed).
fn is_link(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_symlink())
}

/// Whether the marker may be written in `root`: its `.carbon` is a real
/// directory, or not there yet. A link or a file there is the tree's, and
/// writing through it would land outside the copy (zaru ITEM-1868).
pub fn folder_is_ours(root: &Path) -> bool {
    match std::fs::symlink_metadata(root.join(DIR)) {
        Ok(meta) => meta.file_type().is_dir(),
        Err(e) => e.kind() == std::io::ErrorKind::NotFound,
    }
}

/// The marker of the copy at `root` itself. One that does not parse is none.
pub fn at(root: &Path) -> Option<Marker> {
    let text = std::fs::read_to_string(root.join(DIR).join(FILE)).ok()?;
    let m: Marker = serde_json::from_str(&text).ok()?;
    (m.format == FORMAT).then_some(m)
}

/// The nearest marker at or above `start` (a file or a directory): its root
/// and contents. One behind a link is not the CLI's and is passed over.
pub fn find(start: &Path) -> Option<(PathBuf, Marker)> {
    let abs = std::path::absolute(start).ok()?;
    let mut dir = if abs.is_dir() {
        abs
    } else {
        abs.parent()?.to_path_buf()
    };
    loop {
        let f = dir.join(DIR).join(FILE);
        let is_real = f.symlink_metadata().is_ok_and(|m| m.is_file());
        if is_real && folder_is_ours(&dir) {
            return at(&dir).map(|m| (dir, m));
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
            release: None,
            partial,
            path_prefix: prefix.map(str::to_owned),
            perspective: None,
            through: None,
            composition_hash: None,
            manifest_sha256: None,
            for_agents: false,
            owner: None,
            entries: BTreeMap::from([("src/a.rs".to_string(), "aa".repeat(32))]),
            submodules: BTreeMap::new(),
        }
    }

    // carbon-scm ITEM-2: a copy read through a perspective holds the
    // perspective's paths, so its marker is no base for any entry.
    #[test]
    fn a_perspective_marker_gives_no_base() {
        let mut m = marker(true, None);
        m.perspective = Some("tests-only".into());
        assert_eq!(m.expected("src/a.rs"), Expected::Unknown);
        assert_eq!(m.expected("src/new.rs"), Expected::Unknown);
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

    /// zaru ITEM-1868: a tree may hold a symlink at `.carbon`; the marker
    /// is never written through it, so nothing lands outside the copy.
    #[cfg(unix)]
    #[test]
    fn a_marker_is_never_written_through_a_link_at_carbon() {
        let root = tempfile::tempdir().unwrap();
        let elsewhere = tempfile::tempdir().unwrap();
        std::fs::write(elsewhere.path().join(".gitignore"), "keep\n").unwrap();
        std::os::unix::fs::symlink(elsewhere.path(), root.path().join(DIR)).unwrap();
        assert!(!folder_is_ours(root.path()));
        assert!(write(root.path(), &marker(false, None)).is_err());
        assert_eq!(
            std::fs::read_to_string(elsewhere.path().join(".gitignore")).unwrap(),
            "keep\n"
        );
        assert!(!elsewhere.path().join(FILE).exists());

        // A real folder, and none yet, are the marker's.
        let fresh = tempfile::tempdir().unwrap();
        assert!(folder_is_ours(fresh.path()));
        std::fs::create_dir(fresh.path().join(DIR)).unwrap();
        assert!(folder_is_ours(fresh.path()));

        // A link at the marker's own file is refused too.
        let linked = tempfile::tempdir().unwrap();
        std::fs::create_dir(linked.path().join(DIR)).unwrap();
        let target = elsewhere.path().join("target.txt");
        std::fs::write(&target, "keep\n").unwrap();
        std::os::unix::fs::symlink(&target, linked.path().join(DIR).join(FILE)).unwrap();
        assert!(write(linked.path(), &marker(false, None)).is_err());
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "keep\n");
    }

    /// A `.gitignore` link the tree holds under `.carbon` beside its own
    /// files is left as it is, and the marker is written beside it. Where
    /// the folder is the marker's alone, a link there is refused.
    #[cfg(unix)]
    #[test]
    fn a_gitignore_link_of_the_tree_is_left_and_the_marker_written() {
        let elsewhere = tempfile::tempdir().unwrap();
        let target = elsewhere.path().join("ignore.txt");
        std::fs::write(&target, "keep\n").unwrap();

        let root = tempfile::tempdir().unwrap();
        let link = root.path().join(DIR).join(".gitignore");
        std::fs::create_dir(root.path().join(DIR)).unwrap();
        std::os::unix::fs::symlink(&target, &link).unwrap();
        let mut m = marker(false, None);
        m.record(&format!("{DIR}/.gitignore"), Some(&"bb".repeat(32)));
        write(root.path(), &m).unwrap();
        assert!(root.path().join(DIR).join(FILE).is_file());
        assert!(is_link(&link));
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "keep\n");

        // A link the tree does not name is not taken back as the marker's own.
        let other = tempfile::tempdir().unwrap();
        let star = elsewhere.path().join("star.txt");
        std::fs::write(&star, "*\n").unwrap();
        std::fs::create_dir(other.path().join(DIR)).unwrap();
        let kept = other.path().join(DIR).join(".gitignore");
        std::os::unix::fs::symlink(&star, &kept).unwrap();
        let mut n = marker(false, None);
        n.record(&format!("{DIR}/pipelines/ci.yaml"), Some(&"cc".repeat(32)));
        write(other.path(), &n).unwrap();
        assert!(is_link(&kept));
        assert!(other.path().join(DIR).join(FILE).is_file());

        // The folder is the marker's alone: a link at its `.gitignore` is refused.
        let own = tempfile::tempdir().unwrap();
        std::fs::create_dir(own.path().join(DIR)).unwrap();
        std::os::unix::fs::symlink(&target, own.path().join(DIR).join(".gitignore")).unwrap();
        assert!(write(own.path(), &marker(false, None)).is_err());
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "keep\n");
        assert!(!own.path().join(DIR).join(FILE).exists());
    }

    /// The CLI writes no marker through a link, so one found through a link
    /// is not its own, and the next one above counts.
    #[cfg(unix)]
    #[test]
    fn a_marker_behind_a_link_is_not_found() {
        let copy = tempfile::tempdir().unwrap();
        let own = marker(false, None);
        write(copy.path(), &own).unwrap();
        let mut other = marker(false, None);
        other.workspace = "other".into();
        let data = copy.path().join("data");
        std::fs::create_dir(&data).unwrap();
        let text = serde_json::to_string(&other).unwrap();
        std::fs::write(data.join(FILE), text).unwrap();

        let by_folder = copy.path().join("a");
        std::fs::create_dir(&by_folder).unwrap();
        std::os::unix::fs::symlink(&data, by_folder.join(DIR)).unwrap();
        let by_file = copy.path().join("b");
        std::fs::create_dir_all(by_file.join(DIR)).unwrap();
        std::os::unix::fs::symlink(data.join(FILE), by_file.join(DIR).join(FILE)).unwrap();
        for start in [by_folder, by_file] {
            assert_eq!(find(&start).unwrap().1, own, "{}", start.display());
        }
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
        // zaru ITEM-914: only the marker's exact path is reserved.
        assert!(!is_marker_path(".carbon/pipelines/ci.yaml"));
        assert!(!is_marker_path(".carbon"));
        assert!(!is_marker_path(".carbon/materialized.json.bak"));
    }

    #[test]
    fn submodule_links_are_remembered_and_follow_writes() {
        let mut m = marker(false, None);
        m.record_submodule("vendor/lib", None, Some("tree:ws/repos/lib@v1"));
        assert_eq!(m.expected("vendor/lib"), Expected::Link);
        // A file written over the link replaces it, and back.
        m.record("vendor/lib", Some(&"cc".repeat(32)));
        assert_eq!(m.expected("vendor/lib"), Expected::Hash("cc".repeat(32)));
        assert!(m.submodules.is_empty());
        m.record_submodule("vendor/lib", None, Some("tree:ws/repos/lib@v2"));
        assert_eq!(m.expected("vendor/lib"), Expected::Link);
        assert!(!m.entries.contains_key("vendor/lib"));
        m.record_move("vendor/lib", "third_party/lib");
        assert_eq!(m.expected("vendor/lib"), Expected::Absent);
        assert_eq!(
            m.submodules["third_party/lib"].reference.as_deref(),
            Some("tree:ws/repos/lib@v2")
        );
        m.record("third_party/lib", None);
        assert_eq!(m.expected("third_party/lib"), Expected::Absent);
        // A marker written before submodule links were recorded still reads.
        let old: Marker = serde_json::from_value(serde_json::json!({
            "format": FORMAT, "workspace": "ws", "tree": "repos/app", "tree_id": null,
            "lane": null, "revision_id": 1, "snapshot": null, "partial": false,
            "path_prefix": null, "entries": {}
        }))
        .unwrap();
        assert!(old.submodules.is_empty());
    }
}
