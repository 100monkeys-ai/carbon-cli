//! `carbon patch`: explicit operations with an intent (ADR-0002 D1), never a
//! diff computed from a directory. A file named after `@` is content the user
//! chose to send, not a working copy being synced.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow, bail};
use clap::ArgMatches;
use serde_json::{Map, Value, json};

/// The largest content one upsert carries inline or as one blob.
pub const MAX_INLINE: usize = 4 * 1024 * 1024;

/// One operation as the user gave it, in command-line order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlannedOp {
    Upsert {
        path: String,
        file: PathBuf,
        mode: Option<String>,
    },
    Remove {
        path: String,
    },
    Move {
        from: String,
        to: String,
    },
    Replace {
        path: String,
        old: String,
        new: String,
    },
    /// A submodule link (mode 160000) to another tree at a cut (ADR-0197 O3).
    Submodule {
        path: String,
        reference: String,
    },
}

/// `<entry_path>=@<file>`.
pub fn parse_upsert(spec: &str) -> Result<(String, PathBuf)> {
    let (path, file) = spec
        .split_once("=@")
        .ok_or_else(|| anyhow!("--upsert takes <entry_path>=@<file>, not `{spec}`"))?;
    if path.is_empty() || file.is_empty() {
        bail!("--upsert takes <entry_path>=@<file>, not `{spec}`");
    }
    Ok((path.to_string(), PathBuf::from(file)))
}

/// `<from>=<to>`.
pub fn parse_move(spec: &str) -> Result<(String, String)> {
    match spec.split_once('=') {
        Some((from, to)) if !from.is_empty() && !to.is_empty() => {
            Ok((from.to_string(), to.to_string()))
        }
        _ => bail!("--move takes <from>=<to>, not `{spec}`"),
    }
}

/// `<entry_path>=tree:<workspace>/<tree>@<cut>` for `--submodule`: the
/// reference form the server resolves (ADR-0197 O3). The server checks that
/// the workspace, tree and cut exist and that the caller can read them; this
/// only refuses what cannot be a reference at all, before any call.
pub fn parse_submodule(spec: &str) -> Result<(String, String)> {
    let refused =
        || anyhow!("--submodule takes <entry_path>=tree:<workspace>/<tree>@<cut>, not `{spec}`");
    let (path, reference) = spec.split_once('=').ok_or_else(refused)?;
    let body = reference.strip_prefix("tree:").ok_or_else(refused)?;
    let (location, cut) = body.rsplit_once('@').ok_or_else(refused)?;
    let (workspace, tree) = location.split_once('/').ok_or_else(refused)?;
    if path.is_empty() || workspace.is_empty() || tree.is_empty() || cut.is_empty() {
        return Err(refused());
    }
    Ok((path.to_string(), reference.to_string()))
}

/// `<entry_path>=<mode>` for `--mode`.
pub fn parse_mode(spec: &str) -> Result<(String, String)> {
    match spec.split_once('=') {
        Some((path, mode))
            if matches!(mode, "100644" | "100755" | "120000") && !path.is_empty() =>
        {
            Ok((path.to_string(), mode.to_string()))
        }
        _ => bail!("--mode takes <entry_path>=<100644|100755|120000>, not `{spec}`"),
    }
}

/// `<entry_path>=<reason>` for `carbon lane resolve --replaces`: why the
/// entry's whole text is replaced (carbon-scm ADR-0017 D2, N4).
pub fn parse_replaces(spec: &str) -> Result<(String, String)> {
    match spec.rsplit_once('=') {
        Some((path, reason))
            if matches!(reason, "generated" | "vendored" | "rewrite") && !path.is_empty() =>
        {
            Ok((path.to_string(), reason.to_string()))
        }
        _ => bail!("--replaces takes <entry_path>=<generated|vendored|rewrite>, not `{spec}`"),
    }
}

fn values_with_indices<'a>(m: &'a ArgMatches, id: &str) -> Vec<(usize, &'a String)> {
    match (m.indices_of(id), m.get_many::<String>(id)) {
        (Some(idx), Some(vals)) => idx.zip(vals).collect(),
        _ => Vec::new(),
    }
}

/// The operations of a `patch` command line, in the order they were given.
/// `--replace`, `--old` and `--new` pair up by position.
pub fn ops_from_matches(m: &ArgMatches) -> Result<Vec<PlannedOp>> {
    let mut modes = std::collections::BTreeMap::new();
    for (_, spec) in values_with_indices(m, "mode") {
        let (path, mode) = parse_mode(spec)?;
        modes.insert(path, mode);
    }
    let mut ops: Vec<(usize, PlannedOp)> = Vec::new();
    for (i, spec) in values_with_indices(m, "upsert") {
        let (path, file) = parse_upsert(spec)?;
        let mode = modes.remove(&path);
        ops.push((i, PlannedOp::Upsert { path, file, mode }));
    }
    if let Some(path) = modes.keys().next() {
        bail!("--mode names {path}, which no --upsert writes");
    }
    for (i, path) in values_with_indices(m, "remove") {
        ops.push((i, PlannedOp::Remove { path: path.clone() }));
    }
    for (i, spec) in values_with_indices(m, "move") {
        let (from, to) = parse_move(spec)?;
        ops.push((i, PlannedOp::Move { from, to }));
    }
    for (i, spec) in values_with_indices(m, "submodule") {
        let (path, reference) = parse_submodule(spec)?;
        ops.push((i, PlannedOp::Submodule { path, reference }));
    }
    let replaces = values_with_indices(m, "replace");
    let olds = values_with_indices(m, "old");
    let news = values_with_indices(m, "new");
    if replaces.len() != olds.len() || replaces.len() != news.len() {
        bail!(
            "each --replace <path> needs one --old and one --new ({} --replace, {} --old, {} --new)",
            replaces.len(),
            olds.len(),
            news.len()
        );
    }
    for ((i, path), ((_, old), (_, new))) in replaces.into_iter().zip(olds.into_iter().zip(news)) {
        if old.is_empty() {
            bail!("--old for {path} is empty");
        }
        ops.push((
            i,
            PlannedOp::Replace {
                path: path.clone(),
                old: old.clone(),
                new: new.clone(),
            },
        ));
    }
    ops.sort_by_key(|(i, _)| *i);
    Ok(ops.into_iter().map(|(_, op)| op).collect())
}

/// Operations from a JSON file: an array, or `{"operations": [...]}`, each in
/// `trees.apply_patch`'s own shape.
pub fn ops_from_json(text: &str) -> Result<Vec<Value>> {
    let v: Value = serde_json::from_str(text).context("the operations file is not JSON")?;
    let list = match v {
        Value::Array(a) => a,
        Value::Object(mut o) => match o.remove("operations") {
            Some(Value::Array(a)) => a,
            _ => bail!("the operations file is an object without an `operations` array"),
        },
        _ => bail!("the operations file must be an array of operations"),
    };
    if list.is_empty() {
        bail!("the operations file holds no operation");
    }
    for (i, op) in list.iter().enumerate() {
        let kind = op.get("op").and_then(Value::as_str);
        if !matches!(kind, Some("patch" | "upsert" | "remove" | "move")) {
            bail!("operation {i} has no `op` of patch, upsert, remove or move");
        }
        if op.get("entry_path").and_then(Value::as_str).is_none() {
            bail!("operation {i} has no `entry_path`");
        }
    }
    Ok(list)
}

/// What an upsert sends: the file's text inline, or bytes that must first be
/// stored as a blob.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Content {
    Text(String),
    Binary(Vec<u8>),
}

/// Read an upsert's content.
pub fn read_content(file: &Path) -> Result<Content> {
    let bytes = std::fs::read(file).with_context(|| format!("cannot read {}", file.display()))?;
    if bytes.len() > MAX_INLINE {
        bail!(
            "{} is {} bytes; one upsert carries at most 4 MiB (store larger blobs with blobs.upload_begin/part/complete through `carbon call`, then upsert by sha256 with --ops)",
            file.display(),
            bytes.len()
        );
    }
    Ok(match String::from_utf8(bytes) {
        Ok(text) => Content::Text(text),
        Err(e) => Content::Binary(e.into_bytes()),
    })
}

/// The `trees.apply_patch` operation for a planned one. `blob` is the
/// sha256 of binary content already stored with `blobs.put`.
pub fn op_json(op: &PlannedOp, content: Option<&Content>, blob: Option<&str>) -> Value {
    match op {
        PlannedOp::Upsert { path, mode, .. } => {
            let mut o = Map::new();
            o.insert("op".into(), json!("upsert"));
            o.insert("entry_path".into(), json!(path));
            match (blob, content) {
                (Some(sha), _) => {
                    o.insert("sha256".into(), json!(sha));
                }
                (None, Some(Content::Text(t))) => {
                    o.insert("content_text".into(), json!(t));
                }
                _ => {}
            }
            if let Some(m) = mode {
                o.insert("mode".into(), json!(m));
            }
            Value::Object(o)
        }
        PlannedOp::Remove { path } => json!({"op": "remove", "entry_path": path}),
        PlannedOp::Move { from, to } => json!({"op": "move", "entry_path": from, "to_path": to}),
        PlannedOp::Replace { path, old, new } => {
            json!({"op": "patch", "entry_path": path, "old_string": old, "new_string": new})
        }
        PlannedOp::Submodule { path, reference } => {
            json!({"op": "upsert", "entry_path": path, "mode": "160000", "ref": reference})
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn upsert_and_move_specs() {
        assert_eq!(
            parse_upsert("src/a.rs=@/tmp/a.rs").unwrap(),
            ("src/a.rs".into(), PathBuf::from("/tmp/a.rs"))
        );
        assert!(parse_upsert("src/a.rs=/tmp/a.rs").is_err());
        assert!(parse_upsert("=@x").is_err());
        assert_eq!(parse_move("a=b/c").unwrap(), ("a".into(), "b/c".into()));
        assert!(parse_move("a=").is_err());
        assert!(parse_mode("bin/x=100755").is_ok());
        assert!(parse_mode("bin/x=777").is_err());
        assert_eq!(
            parse_submodule("vendor/p=tree:aegis-architecture/repos/aegis-proto@v1").unwrap(),
            (
                "vendor/p".into(),
                "tree:aegis-architecture/repos/aegis-proto@v1".into()
            )
        );
        assert!(parse_submodule("vendor/p=tree:ws/repos/p").is_err());
        assert!(parse_submodule("vendor/p=ws/repos/p@v1").is_err());
    }

    #[test]
    fn ops_file_shapes() {
        let a = ops_from_json(r#"[{"op":"remove","entry_path":"x"}]"#).unwrap();
        assert_eq!(a.len(), 1);
        let b = ops_from_json(r#"{"operations":[{"op":"move","entry_path":"x","to_path":"y"}]}"#)
            .unwrap();
        assert_eq!(b[0]["to_path"], "y");
        assert!(ops_from_json(r#"[{"op":"chmod","entry_path":"x"}]"#).is_err());
        assert!(ops_from_json("[]").is_err());
    }

    #[test]
    fn op_json_shapes() {
        let up = PlannedOp::Upsert {
            path: "a".into(),
            file: "f".into(),
            mode: Some("100755".into()),
        };
        assert_eq!(
            op_json(&up, Some(&Content::Text("hi".into())), None),
            json!({"op":"upsert","entry_path":"a","content_text":"hi","mode":"100755"})
        );
        assert_eq!(
            op_json(&up, Some(&Content::Binary(vec![0, 159])), Some("ab")),
            json!({"op":"upsert","entry_path":"a","sha256":"ab","mode":"100755"})
        );
        let rep = PlannedOp::Replace {
            path: "p".into(),
            old: "o".into(),
            new: "n".into(),
        };
        assert_eq!(
            op_json(&rep, None, None),
            json!({"op":"patch","entry_path":"p","old_string":"o","new_string":"n"})
        );
        let link = PlannedOp::Submodule {
            path: "vendor/p".into(),
            reference: "tree:ws/repos/p@v1".into(),
        };
        assert_eq!(
            op_json(&link, None, None),
            json!({"op":"upsert","entry_path":"vendor/p","mode":"160000","ref":"tree:ws/repos/p@v1"})
        );
    }
}
