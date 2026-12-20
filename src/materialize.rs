//! `carbon materialize` (ADR-0002 D1): write a disposable build input from
//! `trees.materialize`. Every entry is checked against its SHA-256 and size,
//! the whole answer against its `manifest_sha256`, and nothing is placed at the
//! destination until all of it verifies. The directory carries no marker that
//! would let any command treat it as a checkout: its `.carbon/materialized.json`
//! (carbon-scm ADR-0006 D2) records only what was read, so that a later
//! whole-entry upload can name the version it replaces.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context, Result, anyhow, bail};
use base64::Engine as _;
use serde::Serialize;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use tokio::io::AsyncWriteExt;
use tokio::sync::Semaphore;
use tokio::task::JoinSet;

use crate::seal::{self, ManifestEntry};
use crate::session::Session;

/// Which state of the tree to materialize.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Selector {
    Trunk,
    Lane(String),
    Revision(u64),
    Snapshot(String),
}

#[derive(Debug, Clone)]
pub struct Request {
    pub tree: String,
    pub selector: Selector,
    pub path_prefix: Option<String>,
    pub surface: Option<String>,
    /// A perspective (perspectives.list) that lenses the answer: only its
    /// files, at their paths with its root stripped (carbon-scm ITEM-2).
    pub perspective: Option<String>,
    /// With a lane: the checkpoint the lane is read through, as though it
    /// ended there (carbon-scm ADR-0014 D4; Carbon SCM R5.16b).
    pub through: Option<String>,
    pub recurse: bool,
    pub depth: Option<u8>,
    pub page_size: u32,
}

impl Request {
    pub fn new(tree: impl Into<String>, selector: Selector) -> Self {
        Self {
            tree: tree.into(),
            selector,
            path_prefix: None,
            surface: None,
            perspective: None,
            through: None,
            recurse: false,
            depth: None,
            page_size: 1000,
        }
    }
}

#[derive(Debug, Clone)]
pub struct Options {
    /// Replace a non-empty destination.
    pub replace: bool,
    /// Leave files read-only (0444, executables 0555).
    pub read_only: bool,
    /// Parallel downloads.
    pub concurrency: usize,
    /// Write `.carbon/materialized.json` (ADR-0006 D2).
    pub marker: bool,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            replace: false,
            read_only: false,
            concurrency: 8,
            marker: true,
        }
    }
}

/// A verification failure: the exit status says so (3), and nothing was placed.
#[derive(Debug, thiserror::Error)]
pub enum MaterializeError {
    #[error(
        "{path}: the bytes fetched hash to {actual}, not the {expected} the record names; nothing was written"
    )]
    Digest {
        path: String,
        expected: String,
        actual: String,
    },
    #[error(
        "{path}: {actual} bytes fetched where the record names {expected}; nothing was written"
    )]
    Size {
        path: String,
        expected: u64,
        actual: u64,
    },
    #[error(
        "the answer's entries hash to manifest {actual}, not the {expected} it names; nothing was written"
    )]
    Manifest { expected: String, actual: String },
}

/// What was written.
#[derive(Debug, Serialize)]
pub struct Report {
    pub tree_id: Option<String>,
    pub path: Option<String>,
    pub dir: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lane: Option<Value>,
    /// The checkpoint read through, `{name, sequence}`, when one was.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub through: Option<Value>,
    /// The composition hash of the lane rows read (Carbon SCM R5.35), on a lane.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub composition_hash: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub revision_id: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub snapshot_id: Option<String>,
    pub manifest_sha256: String,
    /// True when the whole answer was hashed and matched its manifest digest.
    pub manifest_verified: bool,
    /// True when a path prefix filtered the answer.
    pub partial: bool,
    pub files: usize,
    pub executables: usize,
    pub symlinks: usize,
    pub bytes: u64,
    pub skipped: Vec<String>,
    pub notes: Vec<String>,
    /// The marker written (ADR-0006 D2), when one was.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub marker: Option<String>,
    /// The record's entries (no URLs), so the report can be saved and checked
    /// offline with `carbon seal verify <dir> --manifest-file <report>`.
    pub entries: Vec<ManifestEntry>,
}

/// A path the record may hold: relative, slash-separated, with no empty,
/// `.`, `..` or `.git` segment, and nothing a filesystem would read as a root.
pub fn validate_entry_path(p: &str) -> Result<()> {
    let bad = p.is_empty()
        || p.starts_with('/')
        || p.contains('\\')
        || p.contains('\0')
        || p.split('/').any(|seg| {
            seg.is_empty() || seg == "." || seg == ".." || seg.eq_ignore_ascii_case(".git")
        })
        || (p.len() >= 2 && p.as_bytes()[1] == b':');
    if bad {
        bail!("the record names an entry path this client will not write: {p:?}");
    }
    Ok(())
}

fn selector_args(args: &mut Map<String, Value>, sel: &Selector) {
    match sel {
        Selector::Trunk => {}
        Selector::Lane(l) => {
            args.insert("lane".into(), json!(l));
        }
        Selector::Revision(r) => {
            args.insert("revision_id".into(), json!(r));
        }
        Selector::Snapshot(s) => {
            args.insert("snapshot_id".into(), json!(s));
        }
    }
}

/// Every page of a `trees.materialize` answer: the first page's fields and all entries.
pub async fn fetch_answer(session: &Session, req: &Request) -> Result<(Value, Vec<Value>)> {
    let mut offset: u64 = 0;
    let mut head: Option<Value> = None;
    let mut entries = Vec::new();
    loop {
        let mut args = Map::new();
        args.insert("path_or_id".into(), json!(req.tree));
        args.insert("limit".into(), json!(req.page_size));
        args.insert("offset".into(), json!(offset));
        selector_args(&mut args, &req.selector);
        if let Some(p) = &req.path_prefix {
            args.insert("path_prefix".into(), json!(p));
        }
        if let Some(s) = &req.surface {
            args.insert("surface".into(), json!(s));
        }
        if let Some(p) = &req.perspective {
            args.insert("perspective".into(), json!(p));
        }
        if let Some(t) = &req.through {
            args.insert("through".into(), json!(t));
        }
        if req.recurse {
            args.insert("recurse".into(), json!(true));
            if let Some(d) = req.depth {
                args.insert("depth".into(), json!(d));
            }
        }
        let mut page = session
            .call("trees.materialize", Value::Object(args))
            .await?;
        if let Some(c) = page.get("conflict").filter(|c| !c.is_null()) {
            bail!(
                "the tree is in conflict on this lane; nothing was written:\n{}",
                crate::output::json(c)
            );
        }
        // A server that does not read through checkpoints answers the whole
        // lane: that is not the read asked for, so nothing is written.
        if let Some(t) = &req.through {
            let answered = page.pointer("/through/name").and_then(Value::as_str);
            if answered != Some(t.as_str()) {
                bail!(
                    "trees.materialize answered the lane, not the lane through checkpoint {t}; the server does not read through lane checkpoints (Carbon SCM R5.16b), so nothing was written"
                );
            }
        }
        let manifest = page
            .get("manifest_sha256")
            .and_then(Value::as_str)
            .ok_or_else(|| anyhow!("trees.materialize answered no manifest_sha256"))?
            .to_string();
        if let Some(h) = &head {
            if h.get("manifest_sha256").and_then(Value::as_str) != Some(manifest.as_str()) {
                bail!(
                    "the tree changed while its pages were read; nothing was written, run it again"
                );
            }
            // carbon-scm ADR-0006 D8: a copy is of one composition, or none.
            if h.get("composition_hash") != page.get("composition_hash") {
                bail!(
                    "the lane changed while its pages were read; nothing was written, run it again"
                );
            }
        }
        if let Some(Value::Array(list)) = page.get_mut("entries").map(Value::take) {
            entries.extend(list);
        }
        let next = page.get("next_offset").and_then(Value::as_u64);
        if head.is_none() {
            head = Some(page);
        }
        match next {
            Some(n) if n > offset => offset = n,
            Some(_) => bail!("trees.materialize answered a next_offset that does not advance"),
            None => break,
        }
    }
    Ok((head.unwrap_or(Value::Null), entries))
}

/// Read a whole blob through `blobs.get`, verified against its digest.
pub async fn read_blob(session: &Session, sha256: &str) -> Result<Vec<u8>> {
    let sha = seal::normalize_digest(sha256, "sha256").map_err(|e| anyhow!(e))?;
    let mut out = Vec::new();
    loop {
        let page = session
            .call("blobs.get", json!({"sha256": sha, "offset": out.len()}))
            .await?;
        let chunk = page
            .get("content_base64")
            .and_then(Value::as_str)
            .ok_or_else(|| anyhow!("blobs.get answered no content_base64"))?;
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(chunk)
            .context("blobs.get answered invalid base64")?;
        let eof = page.get("eof").and_then(Value::as_bool).unwrap_or(true);
        if bytes.is_empty() && !eof {
            bail!("blobs.get answered no bytes before the end of the blob");
        }
        out.extend_from_slice(&bytes);
        if eof {
            break;
        }
    }
    let actual = seal::sha256_hex(&out);
    if actual != sha {
        return Err(MaterializeError::Digest {
            path: format!("blob {sha}"),
            expected: sha,
            actual,
        }
        .into());
    }
    Ok(out)
}

fn is_dir_empty(dir: &Path) -> Result<bool> {
    Ok(std::fs::read_dir(dir)?.next().is_none())
}

fn guard_replace(dir: &Path) -> Result<()> {
    let canon = dir.canonicalize()?;
    let cwd = std::env::current_dir()
        .ok()
        .and_then(|c| c.canonicalize().ok());
    let home = dirs::home_dir().and_then(|h| h.canonicalize().ok());
    if canon.parent().is_none()
        || Some(&canon) == home.as_ref()
        || cwd.as_ref().is_some_and(|c| c.starts_with(&canon))
    {
        bail!(
            "--replace will not remove {}: it is a root, your home directory, or holds the current directory",
            canon.display()
        );
    }
    Ok(())
}

struct Job {
    path: String,
    url: String,
    dest: PathBuf,
    sha256: String,
    size: u64,
}

async fn download_to(http: &reqwest::Client, job: &Job) -> Result<()> {
    let mut resp = http
        .get(&job.url)
        .send()
        .await
        .with_context(|| format!("fetching {}", job.path))?;
    if !resp.status().is_success() {
        bail!(
            "fetching {}: HTTP {} (signed URLs expire; materialize again)",
            job.path,
            resp.status()
        );
    }
    let mut file = tokio::fs::File::create(&job.dest)
        .await
        .with_context(|| format!("cannot write {}", job.dest.display()))?;
    let mut hasher = Sha256::new();
    let mut n: u64 = 0;
    while let Some(chunk) = resp
        .chunk()
        .await
        .with_context(|| format!("fetching {}", job.path))?
    {
        n += chunk.len() as u64;
        if n > job.size {
            return Err(MaterializeError::Size {
                path: job.path.clone(),
                expected: job.size,
                actual: n,
            }
            .into());
        }
        hasher.update(&chunk);
        file.write_all(&chunk).await?;
    }
    file.flush().await?;
    let actual = hex::encode(hasher.finalize());
    if actual != job.sha256 {
        return Err(MaterializeError::Digest {
            path: job.path.clone(),
            expected: job.sha256.clone(),
            actual,
        }
        .into());
    }
    if n != job.size {
        return Err(MaterializeError::Size {
            path: job.path.clone(),
            expected: job.size,
            actual: n,
        }
        .into());
    }
    Ok(())
}

fn resolve_url(endpoint: &str, url: &str) -> Result<String> {
    if url.starts_with("http://") || url.starts_with("https://") {
        return Ok(url.to_string());
    }
    let base = reqwest::Url::parse(endpoint).context("the server URL is not a URL")?;
    Ok(base
        .join(url)
        .context("the answer names an invalid URL")?
        .to_string())
}

#[cfg(unix)]
fn set_mode(path: &Path, exec: bool, read_only: bool) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let mode = match (exec, read_only) {
        (true, false) => 0o755,
        (false, false) => 0o644,
        (true, true) => 0o555,
        (false, true) => 0o444,
    };
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode))?;
    Ok(())
}

#[cfg(not(unix))]
fn set_mode(path: &Path, _exec: bool, read_only: bool) -> Result<()> {
    if read_only {
        let mut p = std::fs::metadata(path)?.permissions();
        p.set_readonly(true);
        std::fs::set_permissions(path, p)?;
    }
    Ok(())
}

#[cfg(unix)]
fn make_symlink(target: &[u8], path: &Path) -> Result<Option<String>> {
    use std::os::unix::ffi::OsStrExt;
    std::os::unix::fs::symlink(std::ffi::OsStr::from_bytes(target), path)?;
    Ok(None)
}

#[cfg(not(unix))]
fn make_symlink(target: &[u8], path: &Path) -> Result<Option<String>> {
    std::fs::write(path, target)?;
    Ok(Some(format!(
        "{}: a symlink, written as a file holding its target on this platform",
        path.display()
    )))
}

/// Materialize a tree into `dir`.
pub async fn materialize(
    session: &Session,
    req: &Request,
    dir: &Path,
    opts: &Options,
) -> Result<Report> {
    if dir.exists() {
        if !dir.is_dir() {
            bail!("{} exists and is not a directory", dir.display());
        }
        if !is_dir_empty(dir)? {
            if !opts.replace {
                bail!(
                    "{} is not empty; materialize writes a fresh directory (pass --replace to replace it)",
                    dir.display()
                );
            }
            guard_replace(dir)?;
        }
    }

    let (head, raw_entries) = fetch_answer(session, req).await?;
    let expected = head
        .get("manifest_sha256")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_ascii_lowercase();

    let mut top: Vec<ManifestEntry> = Vec::new();
    for e in &raw_entries {
        let path = e
            .get("path")
            .and_then(Value::as_str)
            .ok_or_else(|| anyhow!("an entry of the answer has no path"))?;
        validate_entry_path(path)?;
        if e.get("within").is_some_and(|w| !w.is_null()) {
            continue;
        }
        top.push(
            serde_json::from_value(e.clone())
                .with_context(|| format!("the entry at {path} is malformed"))?,
        );
    }
    let partial = req.path_prefix.is_some() || req.perspective.is_some();
    let manifest_verified = if partial {
        false
    } else {
        let actual = seal::manifest_hash(&top).map_err(|e| anyhow!(e))?;
        if actual != expected {
            return Err(MaterializeError::Manifest { expected, actual }.into());
        }
        true
    };

    // Stage next to the destination; place only once everything verifies.
    let abs = std::path::absolute(dir)?;
    let parent = abs
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("."));
    std::fs::create_dir_all(&parent)?;
    let name = abs
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "tree".into());
    let staging = parent.join(format!(".{name}.carbon-staging-{}", std::process::id()));
    if staging.exists() {
        std::fs::remove_dir_all(&staging)?;
    }
    std::fs::create_dir_all(&staging)?;

    let mut report = Report {
        tree_id: head
            .get("tree_id")
            .and_then(Value::as_str)
            .map(str::to_owned),
        path: head.get("path").and_then(Value::as_str).map(str::to_owned),
        dir: abs.display().to_string(),
        lane: head.get("lane").filter(|v| !v.is_null()).cloned(),
        through: head.get("through").filter(|v| !v.is_null()).cloned(),
        composition_hash: head
            .get("composition_hash")
            .and_then(Value::as_str)
            .map(str::to_owned),
        revision_id: head
            .get("revision_id")
            .or_else(|| head.get("trunk_revision_id"))
            .filter(|v| !v.is_null())
            .cloned(),
        snapshot_id: match &req.selector {
            Selector::Snapshot(s) => Some(s.clone()),
            _ => None,
        },
        manifest_sha256: expected,
        manifest_verified,
        partial,
        files: 0,
        executables: 0,
        symlinks: 0,
        bytes: 0,
        skipped: Vec::new(),
        notes: Vec::new(),
        marker: None,
        entries: top,
    };
    if let Some(p) = &req.perspective {
        report.notes.push(format!(
            "the perspective {p} lensed the answer, so the manifest digest was not recomputed; every entry was still checked"
        ));
    } else if partial {
        report
            .notes
            .push("a path prefix filtered the answer, so the manifest digest was not recomputed; every entry was still checked".into());
    }

    let written = write_entries(
        session,
        &raw_entries,
        &staging,
        opts,
        req.recurse,
        &mut report,
    )
    .await;
    if let Err(e) = written {
        let _ = std::fs::remove_dir_all(&staging);
        return Err(e);
    }
    if opts.marker {
        if let Err(e) = write_marker(session, req, &staging, &mut report) {
            let _ = std::fs::remove_dir_all(&staging);
            return Err(e);
        }
    }

    if abs.exists() {
        if let Err(e) = std::fs::remove_dir_all(&abs) {
            let _ = std::fs::remove_dir_all(&staging);
            return Err(anyhow!(e).context(format!("cannot replace {}", abs.display())));
        }
    }
    std::fs::rename(&staging, &abs).with_context(|| format!("cannot place {}", abs.display()))?;
    Ok(report)
}

/// Write `.carbon/materialized.json` into the staged directory: the tree,
/// what was read, every top-level file's SHA-256 and every submodule link's
/// commit and reference. A tree's own `.carbon/` content (its pipelines,
/// say) is recorded like any other entry; only a tree that itself holds the
/// marker's exact path gets no marker, with a note.
fn write_marker(session: &Session, req: &Request, root: &Path, report: &mut Report) -> Result<()> {
    if report
        .entries
        .iter()
        .any(|e| crate::marker::is_marker_path(&e.path))
    {
        report.notes.push(
            "the tree holds .carbon/materialized.json itself, so no materialize marker was written; carbon patch from this copy needs --base <revision> or --expect".into(),
        );
        return Ok(());
    }
    let entries = report
        .entries
        .iter()
        .filter_map(|e| {
            e.sha256
                .as_ref()
                .map(|h| (e.path.clone(), h.to_ascii_lowercase()))
        })
        .collect();
    let submodules = report
        .entries
        .iter()
        .filter(|e| e.mode == "160000")
        .map(|e| {
            (
                e.path.clone(),
                crate::marker::Submodule {
                    commit: e.commit.as_ref().map(|c| c.to_ascii_lowercase()),
                    reference: e.reference.clone(),
                },
            )
        })
        .collect();
    let m = crate::marker::Marker {
        format: crate::marker::FORMAT.into(),
        workspace: session.workspace().to_string(),
        tree: report.path.clone().or_else(|| Some(req.tree.clone())),
        tree_id: report.tree_id.clone(),
        lane: match &req.selector {
            Selector::Lane(l) => Some(l.clone()),
            _ => None,
        },
        revision_id: report.revision_id.clone(),
        snapshot: report.snapshot_id.clone(),
        partial: report.partial,
        path_prefix: req.path_prefix.clone(),
        perspective: req.perspective.clone(),
        through: req.through.clone(),
        composition_hash: match &req.selector {
            Selector::Lane(_) => report.composition_hash.clone(),
            _ => None,
        },
        manifest_sha256: report
            .manifest_verified
            .then(|| report.manifest_sha256.clone()),
        entries,
        submodules,
    };
    crate::marker::write(root, &m)?;
    report.marker = Some(
        std::path::Path::new(&report.dir)
            .join(crate::marker::DIR)
            .join(crate::marker::FILE)
            .display()
            .to_string(),
    );
    Ok(())
}

async fn write_entries(
    session: &Session,
    entries: &[Value],
    root: &Path,
    opts: &Options,
    recurse: bool,
    report: &mut Report,
) -> Result<()> {
    let http = reqwest::Client::builder()
        .user_agent(concat!("carbon/", env!("CARGO_PKG_VERSION")))
        .connect_timeout(std::time::Duration::from_secs(15))
        .build()?;
    let mut jobs = Vec::new();
    let mut via_mcp = Vec::new();
    let mut links = Vec::new();
    let mut modes = Vec::new();

    for e in entries {
        let path = e
            .get("path")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let mode = e
            .get("mode")
            .and_then(Value::as_str)
            .unwrap_or("100644")
            .to_string();
        let size = e.get("size").and_then(Value::as_u64).unwrap_or(0);
        let sha = e
            .get("sha256")
            .and_then(Value::as_str)
            .map(str::to_ascii_lowercase);
        let dest = root.join(&path);
        match mode.as_str() {
            "100644" | "100755" => {
                let sha = sha.ok_or_else(|| anyhow!("the entry at {path} has no sha256"))?;
                if let Some(parent) = dest.parent() {
                    std::fs::create_dir_all(parent)
                        .with_context(|| format!("cannot create the directory of {path}"))?;
                }
                modes.push((dest.clone(), mode == "100755"));
                report.files += 1;
                if mode == "100755" {
                    report.executables += 1;
                }
                report.bytes += size;
                match e.get("url").and_then(Value::as_str) {
                    Some(url) => jobs.push(Job {
                        path,
                        url: resolve_url(session.client.endpoint(), url)?,
                        dest,
                        sha256: sha,
                        size,
                    }),
                    None => via_mcp.push((path, dest, sha, size)),
                }
            }
            "120000" => {
                let sha = sha.ok_or_else(|| anyhow!("the symlink at {path} has no sha256"))?;
                let target = e
                    .get("target")
                    .and_then(Value::as_str)
                    .map(|t| t.as_bytes().to_vec());
                links.push((path, dest, sha, size, target));
            }
            "160000" => {
                let commit = e.get("commit").and_then(Value::as_str).unwrap_or("?");
                let reference = e
                    .get("ref")
                    .and_then(Value::as_str)
                    .map(|r| format!(" ({r})"))
                    .unwrap_or_default();
                if recurse {
                    std::fs::create_dir_all(&dest)?;
                    report.notes.push(format!(
                        "{path}: submodule link to {commit}{reference}; its entries follow under it"
                    ));
                } else {
                    report.skipped.push(format!(
                        "{path}: submodule link to {commit}{reference}, not fetched (pass --recurse)"
                    ));
                }
            }
            other => bail!("the entry at {path} has mode {other}, which this client cannot write"),
        }
    }

    let sem = Arc::new(Semaphore::new(opts.concurrency.max(1)));
    let mut set = JoinSet::new();
    for job in jobs {
        let http = http.clone();
        let sem = sem.clone();
        set.spawn(async move {
            let _permit = sem.acquire_owned().await?;
            download_to(&http, &job).await
        });
    }
    while let Some(res) = set.join_next().await {
        let outcome = match res {
            Ok(r) => r,
            Err(join) => Err(anyhow!(join)),
        };
        if let Err(e) = outcome {
            set.abort_all();
            return Err(e);
        }
    }

    for (path, dest, sha, size) in via_mcp {
        let bytes = read_blob(session, &sha)
            .await
            .with_context(|| format!("reading {path}"))?;
        if bytes.len() as u64 != size {
            return Err(MaterializeError::Size {
                path,
                expected: size,
                actual: bytes.len() as u64,
            }
            .into());
        }
        std::fs::write(&dest, &bytes)?;
    }

    for (dest, exec) in &modes {
        set_mode(dest, *exec, opts.read_only)?;
    }

    // Symlinks last, so that no file above is ever written through one.
    for (path, dest, sha, size, target) in links {
        let target = match target {
            Some(t) => t,
            None => read_blob(session, &sha)
                .await
                .with_context(|| format!("reading {path}"))?,
        };
        let actual = seal::sha256_hex(&target);
        if actual != sha {
            return Err(MaterializeError::Digest {
                path,
                expected: sha,
                actual,
            }
            .into());
        }
        if target.len() as u64 != size {
            return Err(MaterializeError::Size {
                path,
                expected: size,
                actual: target.len() as u64,
            }
            .into());
        }
        if let Some(parent) = dest.parent() {
            std::fs::create_dir_all(parent)?;
        }
        if let Some(note) = make_symlink(&target, &dest)? {
            report.notes.push(note);
        }
        report.symlinks += 1;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn entry_paths() {
        for ok in [
            "README.md",
            "src/a.rs",
            ".github/workflows/ci.yml",
            "a/.gitignore",
        ] {
            assert!(validate_entry_path(ok).is_ok(), "{ok}");
        }
        for bad in [
            "",
            "/etc/passwd",
            "../x",
            "a/../b",
            "a//b",
            "./a",
            ".git/config",
            "a\\b",
            "C:/x",
        ] {
            assert!(validate_entry_path(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn relative_urls_join_the_server() {
        assert_eq!(
            resolve_url("https://h.example/api/mcp", "/blob/x").unwrap(),
            "https://h.example/blob/x"
        );
        assert_eq!(
            resolve_url("https://h/api/mcp", "https://o/x").unwrap(),
            "https://o/x"
        );
    }
}
