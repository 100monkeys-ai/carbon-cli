//! Offline verification (ADR-0002 D5): `carbon seal verify` checks, with no
//! network access, a materialized directory against its manifest digest, a
//! rendered git commit's `Carbon-*` trailers against the directory, and a seal's
//! bytes, hash and Ed25519 signature, all as the specification's chapters 2
//! and 7 define them.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use anyhow::{Context, Result, anyhow, bail};
use serde::Serialize;
use serde_json::Value;

use crate::git::{self, GitEntry};
use crate::seal::{self, ManifestEntry};

/// One file, symlink or executable found on disk.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ScannedEntry {
    pub path: String,
    pub mode: String,
    pub size: u64,
    pub sha256: String,
    pub git_id: String,
}

impl ScannedEntry {
    pub fn manifest_entry(&self) -> ManifestEntry {
        ManifestEntry::file(&self.path, &self.mode, &self.sha256, self.size)
    }
}

/// Every file and symlink under `root`, in manifest order. Empty directories
/// are not entries (as in git); a top-level `.git` directory is skipped so a
/// git mirror's checkout can be verified in place. A materialize marker
/// (ADR-0006 D2) is skipped: its file, and the whole top-level `.carbon`
/// folder when the marker says the tree holds nothing there of its own; a
/// tree's own `.carbon/` files (its pipelines, say) are scanned (zaru ITEM-914).
pub fn scan_dir(root: &Path) -> Result<Vec<ScannedEntry>> {
    let meta =
        std::fs::metadata(root).with_context(|| format!("cannot read {}", root.display()))?;
    if !meta.is_dir() {
        bail!("{} is not a directory", root.display());
    }
    let mut out = Vec::new();
    walk(root, root, &mut out)?;
    out.sort_by(|a, b| a.path.as_bytes().cmp(b.path.as_bytes()));
    Ok(out)
}

fn walk(root: &Path, dir: &Path, out: &mut Vec<ScannedEntry>) -> Result<()> {
    for entry in std::fs::read_dir(dir).with_context(|| format!("cannot read {}", dir.display()))? {
        let entry = entry?;
        let path = entry.path();
        let rel = path.strip_prefix(root)?;
        let mut parts = Vec::new();
        for c in rel.components() {
            parts.push(
                c.as_os_str()
                    .to_str()
                    .ok_or_else(|| anyhow!("{} is not a UTF-8 path", path.display()))?
                    .to_string(),
            );
        }
        let rel = parts.join("/");
        let meta = std::fs::symlink_metadata(&path)?;
        let ft = meta.file_type();
        if ft.is_symlink() {
            let target = link_bytes(&std::fs::read_link(&path)?);
            out.push(ScannedEntry {
                path: rel,
                mode: "120000".into(),
                size: target.len() as u64,
                sha256: seal::sha256_hex(&target),
                git_id: git::blob_id(&target),
            });
        } else if ft.is_dir() {
            if dir == root && rel == ".git" {
                continue;
            }
            if dir == root
                && rel == crate::marker::DIR
                && marker_owns(&path.join(crate::marker::FILE))
            {
                continue;
            }
            walk(root, &path, out)?;
        } else if ft.is_file() {
            if crate::marker::is_marker_path(&rel) {
                continue;
            }
            let bytes =
                std::fs::read(&path).with_context(|| format!("cannot read {}", path.display()))?;
            out.push(ScannedEntry {
                path: rel,
                mode: if is_exec(&meta) { "100755" } else { "100644" }.into(),
                size: bytes.len() as u64,
                sha256: seal::sha256_hex(&bytes),
                git_id: git::blob_id(&bytes),
            });
        }
    }
    Ok(())
}

/// True when `file` is a materialize marker that says the tree holds nothing
/// under `.carbon/`, so the folder is the marker's alone. A marker that does
/// not parse claims only its own file.
fn marker_owns(file: &Path) -> bool {
    std::fs::read_to_string(file)
        .ok()
        .and_then(|t| serde_json::from_str::<crate::marker::Marker>(&t).ok())
        .is_some_and(|m| m.owns_folder())
}

#[cfg(unix)]
fn is_exec(meta: &std::fs::Metadata) -> bool {
    use std::os::unix::fs::PermissionsExt;
    meta.permissions().mode() & 0o111 != 0
}

#[cfg(not(unix))]
fn is_exec(_meta: &std::fs::Metadata) -> bool {
    false
}

#[cfg(unix)]
fn link_bytes(p: &Path) -> Vec<u8> {
    use std::os::unix::ffi::OsStrExt;
    p.as_os_str().as_bytes().to_vec()
}

#[cfg(not(unix))]
fn link_bytes(p: &Path) -> Vec<u8> {
    p.to_string_lossy().replace('\\', "/").into_bytes()
}

/// One check and its outcome.
#[derive(Debug, Clone, Serialize)]
pub struct Check {
    pub check: String,
    pub ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

/// What `seal verify` found.
#[derive(Debug, Default, Serialize)]
pub struct Report {
    /// True when every check passed; null when nothing was compared.
    pub valid: Option<bool>,
    pub checks: Vec<Check>,
    /// Digests computed here.
    pub computed: BTreeMap<String, String>,
    /// What was not verified, and why.
    pub not_verified: Vec<String>,
}

impl Report {
    fn check(&mut self, name: impl Into<String>, ok: bool, detail: Option<String>) {
        self.checks.push(Check {
            check: name.into(),
            ok,
            detail,
        });
    }

    fn equal(&mut self, name: &str, expected: &str, actual: &str) {
        let ok = expected.eq_ignore_ascii_case(actual);
        let detail = (!ok).then(|| format!("expected {expected}, computed {actual}"));
        self.check(name, ok, detail);
    }

    fn finish(mut self) -> Self {
        self.valid = if self.checks.is_empty() {
            None
        } else {
            Some(self.checks.iter().all(|c| c.ok))
        };
        self
    }
}

/// The inputs of one `seal verify`.
#[derive(Debug, Default)]
pub struct Inputs<'a> {
    /// A materialized directory or a git mirror's checkout.
    pub dir: Option<&'a Path>,
    /// An expected manifest digest.
    pub manifest: Option<String>,
    /// A saved `trees.get` / `trees.materialize` answer or `carbon materialize --json` report.
    pub manifest_file: Option<Value>,
    /// A raw commit object (`git cat-file commit <id>`).
    pub commit: Option<Vec<u8>>,
    pub commit_id: Option<String>,
    /// Seal fields, bare or wrapped as `{"fields": {...}, "seal_hash", "signature", "public_key", "key_id"}`.
    pub seal: Option<Value>,
    pub seal_hash: Option<String>,
    pub signature: Option<String>,
    pub public_key: Option<String>,
    pub key_id: Option<String>,
}

/// Run every check the inputs allow.
pub fn run(inputs: Inputs<'_>) -> Result<Report> {
    let mut r = Report::default();

    // The record's answer, when one was saved.
    let mut record_entries: Option<Vec<ManifestEntry>> = None;
    let mut expected_manifests: Vec<(String, String)> = Vec::new();
    if let Some(m) = &inputs.manifest {
        expected_manifests.push((
            "--manifest".into(),
            seal::normalize_digest(m, "--manifest").map_err(|e| anyhow!(e))?,
        ));
    }
    if let Some(file) = &inputs.manifest_file {
        let claimed = file
            .get("manifest_sha256")
            .and_then(Value::as_str)
            .map(str::to_owned);
        if let Some(entries) = file.get("entries").and_then(Value::as_array) {
            let mut list = Vec::new();
            for e in entries {
                if e.get("within").is_some_and(|w| !w.is_null()) {
                    continue;
                }
                list.push(
                    serde_json::from_value::<ManifestEntry>(e.clone())
                        .context("an entry of the manifest file is not a manifest entry")?,
                );
            }
            let complete = file.get("next_offset").is_none_or(Value::is_null)
                && file.get("partial").is_none_or(|p| p == false);
            if complete {
                let computed = seal::manifest_hash(&list).map_err(|e| anyhow!(e))?;
                if let Some(c) = &claimed {
                    r.equal(
                        "manifest file: its entries hash to its manifest_sha256",
                        c,
                        &computed,
                    );
                }
                record_entries = Some(list);
            } else {
                r.not_verified.push(
                    "the manifest file holds one page of entries (next_offset is set, or it was filtered); save every page"
                        .into(),
                );
            }
        }
        if let Some(c) = claimed {
            expected_manifests.push(("manifest file".into(), c.to_ascii_lowercase()));
        }
    }

    // The directory.
    let mut manifest_of_dir: Option<String> = None;
    let mut git_entries: Option<Vec<GitEntry>> = None;
    if let Some(dir) = inputs.dir {
        let scanned = scan_dir(dir)?;
        let mut entries: Vec<ManifestEntry> =
            scanned.iter().map(ScannedEntry::manifest_entry).collect();
        let mut gits: Vec<GitEntry> = scanned
            .iter()
            .map(|s| GitEntry {
                path: s.path.clone(),
                mode: s.mode.clone(),
                id: s.git_id.clone(),
            })
            .collect();
        if scanned.iter().any(|s| s.path == ".carbon/perspective.json") {
            r.not_verified.push(
                ".carbon/perspective.json: its seal is not verified by this version (the client-side perspective seal is not yet specified); it is checked as an ordinary file"
                    .into(),
            );
        }
        if let Some(record) = &record_entries {
            compare_dir(&mut r, &scanned, record);
            if !cfg!(unix) {
                // No exec bits or symlinks on this platform: take the record's
                // mode for content that matches it.
                for (e, g) in entries.iter_mut().zip(gits.iter_mut()) {
                    let same = |x: &&ManifestEntry| {
                        x.path == e.path
                            && x.sha256.as_deref().map(str::to_ascii_lowercase) == e.sha256
                    };
                    if let Some(rec) = record.iter().find(same) {
                        e.mode = rec.mode.clone();
                        g.mode = rec.mode.clone();
                    }
                }
            }
            for e in record.iter().filter(|e| e.mode == "160000") {
                entries.push(e.clone());
                if let Some(c) = &e.commit {
                    gits.push(GitEntry {
                        path: e.path.clone(),
                        mode: e.mode.clone(),
                        id: c.clone(),
                    });
                }
                r.not_verified.push(format!(
                    "submodule link at {}: taken from the record's answer; its content is not on disk to check",
                    e.path
                ));
            }
        }
        let computed = seal::manifest_hash(&entries).map_err(|e| anyhow!(e))?;
        r.computed
            .insert("manifest_sha256".into(), computed.clone());
        for (source, expected) in &expected_manifests {
            r.equal(
                &format!("directory: its manifest digest equals {source}"),
                expected,
                &computed,
            );
        }
        if !cfg!(unix) {
            r.not_verified.push(
                "executable bits: this platform keeps none, so every file is read as 100644".into(),
            );
        }
        manifest_of_dir = Some(computed);
        git_entries = Some(gits);
    } else if let Some(record) = &record_entries {
        let computed = seal::manifest_hash(record).map_err(|e| anyhow!(e))?;
        r.computed
            .insert("manifest_sha256".into(), computed.clone());
        manifest_of_dir = Some(computed);
    }
    let manifest_now =
        manifest_of_dir.or_else(|| expected_manifests.first().map(|(_, m)| m.clone()));

    // The seal.
    let mut seal_hash_now: Option<String> = None;
    if let Some(seal_input) = &inputs.seal {
        seal_hash_now = Some(check_seal(
            &mut r,
            seal_input,
            &inputs,
            manifest_now.as_deref(),
        )?);
    }

    // The commit.
    if let Some(bytes) = &inputs.commit {
        let id = git::object_id("commit", bytes);
        r.computed.insert("commit_id".into(), id.clone());
        if let Some(expected) = &inputs.commit_id {
            r.equal("commit: its object id equals --commit-id", expected, &id);
        }
        let text = std::str::from_utf8(bytes).context("the commit is not UTF-8")?;
        let info = git::parse_commit(text).map_err(|e| anyhow!(e))?;
        for t in git::COMMIT_TRAILERS {
            let ok = info.trailer(t).is_some();
            r.check(format!("commit: carries the {t} trailer"), ok, None);
        }
        if let (Some(trailer), Some(m)) = (info.trailer("Carbon-Manifest"), &manifest_now) {
            r.equal(
                "commit: Carbon-Manifest equals the manifest digest",
                trailer,
                m,
            );
        } else if info.trailer("Carbon-Manifest").is_some() {
            r.not_verified.push(
                "Carbon-Manifest: nothing to compare it with; pass a directory, --manifest or --manifest-file".into(),
            );
        }
        if let Some(gits) = &git_entries {
            let tree = git::tree_id(gits).map_err(|e| anyhow!(e))?;
            r.computed.insert("git_tree".into(), tree.clone());
            if let Some(t) = &info.tree {
                r.equal("commit: its tree is the directory's git tree", t, &tree);
            }
        } else {
            r.not_verified
                .push("commit tree: pass the directory to recompute its git tree id".into());
        }
        match (info.trailer("Carbon-Seal"), &seal_hash_now) {
            (Some("unsealed"), _) => r
                .not_verified
                .push("Carbon-Seal: the commit names an unsealed revision".into()),
            (Some(s), Some(h)) => r.equal("commit: Carbon-Seal equals the seal hash", s, h),
            (Some(_), None) => r.not_verified.push(
                "Carbon-Seal: needs the revision's seal fields (--seal-file); offline, the CLI holds no record to rebuild them from"
                    .into(),
            ),
            (None, _) => {}
        }
    }

    if inputs.dir.is_none()
        && inputs.commit.is_none()
        && inputs.seal.is_none()
        && inputs.manifest_file.is_none()
    {
        bail!("nothing to verify: pass a directory, --manifest-file, --commit or --seal-file");
    }
    Ok(r.finish())
}

fn compare_dir(r: &mut Report, scanned: &[ScannedEntry], record: &[ManifestEntry]) {
    let on_disk: BTreeMap<&str, &ScannedEntry> =
        scanned.iter().map(|s| (s.path.as_str(), s)).collect();
    let mut seen = BTreeSet::new();
    let mut problems = Vec::new();
    for e in record {
        if e.mode == "160000" {
            if let Some(s) = on_disk.get(e.path.as_str()) {
                problems.push(format!(
                    "{} is a submodule link in the record but a file on disk",
                    s.path
                ));
                seen.insert(e.path.as_str());
            }
            continue;
        }
        seen.insert(e.path.as_str());
        match on_disk.get(e.path.as_str()) {
            None => problems.push(format!("{} is missing", e.path)),
            Some(s) => {
                let sha = e.sha256.as_deref().unwrap_or("").to_ascii_lowercase();
                if s.sha256 != sha {
                    problems.push(format!(
                        "{} has sha256 {} on disk, {} in the record",
                        e.path, s.sha256, sha
                    ));
                } else if s.size != e.size {
                    problems.push(format!(
                        "{} has {} bytes on disk, {} in the record",
                        e.path, s.size, e.size
                    ));
                } else if s.mode != e.mode && cfg!(unix) {
                    problems.push(format!(
                        "{} has mode {} on disk, {} in the record",
                        e.path, s.mode, e.mode
                    ));
                }
            }
        }
    }
    for s in scanned {
        if !seen.contains(s.path.as_str()) {
            problems.push(format!("{} is on disk but not in the record", s.path));
        }
    }
    let ok = problems.is_empty();
    let detail = (!ok).then(|| {
        let more = problems.len().saturating_sub(10);
        let mut d = problems.into_iter().take(10).collect::<Vec<_>>().join("; ");
        if more > 0 {
            d.push_str(&format!("; and {more} more"));
        }
        d
    });
    r.check(
        "directory: every entry matches the record's answer",
        ok,
        detail,
    );
}

fn check_seal(
    r: &mut Report,
    input: &Value,
    inputs: &Inputs<'_>,
    manifest: Option<&str>,
) -> Result<String> {
    let wrapped = input
        .get("fields")
        .or_else(|| input.get("seal"))
        .filter(|v| v.is_object());
    let fields = wrapped.unwrap_or(input);
    let pick = |flag: &Option<String>, keys: &[&str]| -> Option<String> {
        flag.clone().or_else(|| {
            wrapped.and(
                keys.iter()
                    .find_map(|k| input.get(*k).and_then(Value::as_str).map(str::to_owned)),
            )
        })
    };
    let bytes = seal::seal_bytes(fields).map_err(|e| anyhow!("the seal is broken: {e}"))?;
    let hash = seal::sha256_hex(bytes.as_bytes());
    r.computed.insert("seal_hash".into(), hash.clone());
    if let Some(expected) = pick(&inputs.seal_hash, &["seal_hash"]) {
        r.equal("seal: its bytes hash to the seal hash", &expected, &hash);
    }
    if fields.get("kind").and_then(Value::as_str) == Some("tree") {
        if let (Some(content), Some(m)) =
            (fields.get("content_hash").and_then(Value::as_str), manifest)
        {
            r.equal(
                "seal: a tree seal's content_hash equals the manifest digest",
                content,
                m,
            );
        }
    }
    let signature = pick(&inputs.signature, &["signature", "seal_sig"]);
    let public_key = pick(&inputs.public_key, &["public_key"]);
    let key_id = pick(&inputs.key_id, &["key_id", "seal_key_id"]);
    match (signature, public_key) {
        (Some(sig), Some(pk)) => {
            let sig: [u8; 64] = seal::decode_bytes(&sig, "the signature").map_err(|e| anyhow!(e))?;
            let pk: [u8; 32] = seal::decode_bytes(&pk, "the public key").map_err(|e| anyhow!(e))?;
            if let Some(kid) = &key_id {
                r.equal("seal: the public key is the key the seal names", kid, &seal::key_id(&pk));
            }
            let verdict = seal::verify_signature(bytes.as_bytes(), &sig, &pk);
            r.check("seal: the Ed25519 signature verifies", verdict.is_ok(), verdict.err());
        }
        (Some(_), None) => r.not_verified.push(
            "signature: given, but no public key; pass --public-key (the CLI ships no key and fetches none offline)".into(),
        ),
        (None, _) => r
            .not_verified
            .push("signature: none given, so the seal is checked as hash-linked and unsigned".into()),
    }
    Ok(hash)
}

/// Human rendering of a report.
pub fn render(r: &Report) -> String {
    let mut out = String::new();
    for c in &r.checks {
        out.push_str(&format!(
            "{} {}\n",
            if c.ok { "ok  " } else { "FAIL" },
            c.check
        ));
        if let Some(d) = &c.detail {
            out.push_str(&format!("     {d}\n"));
        }
    }
    for (k, v) in &r.computed {
        out.push_str(&format!("computed {k}: {v}\n"));
    }
    for n in &r.not_verified {
        out.push_str(&format!("not verified: {n}\n"));
    }
    out.push_str(match r.valid {
        Some(true) => "valid\n",
        Some(false) => "INVALID\n",
        None => "nothing was compared: the computed digests are shown\n",
    });
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn write(dir: &Path, rel: &str, bytes: &[u8]) {
        let p = dir.join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, bytes).unwrap();
    }

    #[test]
    fn scans_in_manifest_order_and_skips_git() {
        let tmp = tempfile::tempdir().unwrap();
        write(tmp.path(), "b.txt", b"b");
        write(tmp.path(), "a/x.txt", b"hello\n");
        write(tmp.path(), ".git/HEAD", b"ref");
        std::fs::create_dir_all(tmp.path().join("empty")).unwrap();
        let s = scan_dir(tmp.path()).unwrap();
        let paths: Vec<&str> = s.iter().map(|e| e.path.as_str()).collect();
        assert_eq!(paths, vec!["a/x.txt", "b.txt"]);
        assert_eq!(s[0].git_id, "ce013625030ba8dba906f756967f9e9ca394464a");
    }

    #[test]
    fn a_materialized_copy_scans_the_trees_own_carbon_files_and_not_the_marker() {
        // zaru ITEM-914: a tree may hold `.carbon/` content of its own, such as
        // Carbon pipelines at `.carbon/pipelines/*.yaml`. Only the marker's
        // exact path is the CLI's.
        let tmp = tempfile::tempdir().unwrap();
        write(tmp.path(), "a.txt", b"a");
        write(tmp.path(), ".carbon/pipelines/ci.yaml", b"on: push\n");
        write(
            tmp.path(),
            ".carbon/materialized.json",
            br#"{"format":"carbon-materialized/1","workspace":"ws","partial":false,
                "entries":{"a.txt":"00",".carbon/pipelines/ci.yaml":"00"}}"#,
        );
        let s = scan_dir(tmp.path()).unwrap();
        let paths: Vec<&str> = s.iter().map(|e| e.path.as_str()).collect();
        assert_eq!(paths, vec![".carbon/pipelines/ci.yaml", "a.txt"]);

        // The folder the marker made for itself is skipped whole, its
        // `.gitignore` included, when the tree holds nothing there.
        let own = tempfile::tempdir().unwrap();
        write(own.path(), "a.txt", b"a");
        write(own.path(), ".carbon/.gitignore", b"*\n");
        write(
            own.path(),
            ".carbon/materialized.json",
            br#"{"format":"carbon-materialized/1","workspace":"ws","partial":false,"entries":{"a.txt":"00"}}"#,
        );
        let s = scan_dir(own.path()).unwrap();
        let paths: Vec<&str> = s.iter().map(|e| e.path.as_str()).collect();
        assert_eq!(paths, vec!["a.txt"]);
    }

    #[test]
    fn directory_against_manifest_file() {
        let tmp = tempfile::tempdir().unwrap();
        write(tmp.path(), "README.md", b"hello\n");
        let entries = vec![ManifestEntry::file(
            "README.md",
            "100644",
            &seal::blob_hash(b"hello\n"),
            6,
        )];
        let m = seal::manifest_hash(&entries).unwrap();
        let file = json!({"manifest_sha256": m, "entries": entries, "next_offset": null});
        let report = run(Inputs {
            dir: Some(tmp.path()),
            manifest_file: Some(file.clone()),
            ..Inputs::default()
        })
        .unwrap();
        assert_eq!(report.valid, Some(true), "{report:?}");

        write(tmp.path(), "README.md", b"hellO\n");
        let report = run(Inputs {
            dir: Some(tmp.path()),
            manifest_file: Some(file),
            ..Inputs::default()
        })
        .unwrap();
        assert_eq!(report.valid, Some(false));
    }

    #[test]
    fn nothing_to_compare_is_not_valid_or_invalid() {
        let tmp = tempfile::tempdir().unwrap();
        write(tmp.path(), "a", b"x");
        let report = run(Inputs {
            dir: Some(tmp.path()),
            ..Inputs::default()
        })
        .unwrap();
        assert_eq!(report.valid, None);
        assert!(report.computed.contains_key("manifest_sha256"));
    }

    #[test]
    fn seal_file_with_signature() {
        use ed25519_dalek::Signer as _;
        let fields = json!({
            "v": "nn-seal/1", "kind": "snapshot", "workspace_id": "w", "snapshot_id": "s",
            "manifest_sha256": "b".repeat(64), "prev_seal_hash": null, "actor": "u", "at": "1"
        });
        let bytes = seal::seal_bytes(&fields).unwrap();
        let key = ed25519_dalek::SigningKey::from_bytes(&[9u8; 32]);
        let sig = hex::encode(key.sign(bytes.as_bytes()).to_bytes());
        let pk = hex::encode(key.verifying_key().to_bytes());
        let wrapped = json!({
            "fields": fields, "seal_hash": seal::sha256_hex(bytes.as_bytes()),
            "signature": sig, "public_key": pk,
            "key_id": seal::key_id(&key.verifying_key().to_bytes())
        });
        let report = run(Inputs {
            seal: Some(wrapped.clone()),
            ..Inputs::default()
        })
        .unwrap();
        assert_eq!(report.valid, Some(true), "{report:?}");

        let mut bad = wrapped;
        bad["fields"]["at"] = json!("2");
        let report = run(Inputs {
            seal: Some(bad),
            ..Inputs::default()
        })
        .unwrap();
        assert_eq!(report.valid, Some(false));
    }
}
