//! The Carbon MCP API catalog as canonical JSON (ADR-0004 D6, ADR-0009).
//!
//! The Carbon MCP API is exactly the SCM tools: the tools the role table
//! of specification chapter 8.2 names (R8.3a), with no resource and no
//! prompt (ADR-0009 D1). A server marks each of them in `tools/list` with
//! `_meta["carbon-scm.com/api"]` set to the API version it serves, and marks
//! no other tool so (D2). A catalog is the `initialize` answer's protocol
//! version, `serverInfo` (the server's own name and version) and the API
//! version it implements, its `_meta["carbon-scm.com/api"]` (ADR-0009,
//! Update of 2026-12-20), and every tool `tools/list` marks, with its
//! schemas; a server's other tools, resources and prompts are its own and
//! are not in it. `carbon api catalog` captures it; this module gives it one
//! canonical form, so that two captures of the same catalog are the same
//! bytes and the same `catalog_sha256`:
//!
//! - each tool is kept without the marker, which names the version and so is
//!   not in the hash; `_meta` goes too when nothing else is left in it;
//! - every object's keys are sorted (by UTF-8 bytes), at every depth;
//! - `tools` and `prompts` are sorted by `name`, resources by `uri`, and
//!   resource templates by `uriTemplate`;
//! - the file is that value pretty-printed with two spaces and one final
//!   newline;
//! - `catalog_sha256` is the SHA-256 of the compact canonical JSON (sorted
//!   keys, no whitespace) of the object holding only `prompts`, `resources`
//!   and `tools`. The version fields and the server's build are not in the
//!   hash: the hash names the surface, the version names its place in the
//!   semver line.
//!
//! A catalog says nothing about time or about who captured it, so the same
//! surface always gives the same file. `tools/list` answers what the
//! calling token may see: capture with a token that holds every SCM tool.

use std::collections::{BTreeMap, BTreeSet};

use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

use crate::mcp::parse_semver;

/// The catalog format this crate writes and reads.
pub const FORMAT: &str = "carbon-mcp-catalog/1";

/// The `_meta` key that marks a Carbon MCP API tool in `tools/list` (ADR-0009 D2).
pub const API_META_KEY: &str = "carbon-scm.com/api";

/// The SCM tools: the Carbon MCP API this carbon speaks, by the rows of
/// specification chapter 8.2's role table (R8.3a). `api/catalog.json` holds
/// exactly these (ADR-0009 D4).
pub const SCM_TOOLS: &[&str] = &[
    // viewer: every read, lanes.approve and snapshots.approve, and the
    // clearance verdicts and comments
    "trees.get",
    "trees.materialize",
    "trees.diff",
    "trees.semantic_diff",
    "trees.grep",
    "trees.blame",
    "blobs.get",
    "library.read_path",
    "library.list",
    "library.revisions",
    // carbon-scm ADR-0016 D8 (Carbon MCP API 4.0.0): the seat reads.
    "seats.get",
    "seats.list",
    "changesets.get",
    "changesets.list",
    "changesets.export",
    "lanes.list",
    "lanes.get",
    "lanes.conflicts",
    "lanes.diff",
    "lanes.export",
    "snapshots.get",
    "snapshots.list",
    "snapshots.materialize",
    "cuts.list",
    "cuts.notes",
    "archives.verify",
    "archives.deploy_status",
    // carbon-scm ADR-0010 D8 (Carbon MCP API 4.0.0): a pending's reads and approval.
    "archives.pending",
    "archives.approve",
    // carbon-scm ADR-0025 (Carbon MCP API 5.1.0): the releases of a code tree.
    "releases.get",
    "releases.list",
    "chain.verify",
    "clearances.get",
    "clearances.list",
    "lanes.approve",
    "snapshots.approve",
    "clearances.review",
    "clearances.comment",
    "clearances.resolve_thread",
    // R8.19: needs a session on a seat as well (Carbon MCP API 3.5.0)
    "sessions.report_usage",
    // editor: every write that lands or stores
    "trees.put",
    "trees.apply_patch",
    "trees.fork",
    "trees.sync_from_upstream",
    "lanes.compact",
    "blobs.put",
    "blobs.upload_begin",
    "blobs.upload_part",
    "blobs.upload_complete",
    "library.put_at_path",
    "changesets.apply",
    "changesets.revert",
    "lanes.create",
    "lanes.land",
    "lanes.merge",
    "lanes.abandon",
    "lanes.set_owner",
    // carbon-scm ADR-0019 (Carbon MCP API 5.0.0): the items a lane serves.
    "lanes.link_item",
    "lanes.unlink_item",
    "lanes.resolve",
    "lanes.drop_patch",
    "lanes.import_patch",
    "snapshots.prepare",
    "snapshots.cut",
    "archives.render",
    // carbon-scm ADR-0010 D8: an admin's for a push.
    "archives.prepare",
    "clearances.request",
    "clearances.withdraw",
    "clearances.apply_suggestion",
    // lane checkpoints (Carbon MCP API 3.3.0)
    "lanes.set_checkpoint",
    "lanes.unset_checkpoint",
    // carbon-scm ADR-0025 (Carbon MCP API 5.1.0). Pausing is a person's act.
    "releases.prepare",
    "releases.make",
    "releases.abandon",
    "releases.pause",
    // admin
    "trees.set_visibility",
    "trees.blame_truncate",
    "snapshots.revert",
    "snapshots.void",
    // a person's acts as well (Carbon MCP API 5.1.0)
    "releases.withdraw",
    "releases.resume",
    "archives.set_remote",
    "archives.push",
    "hooks.create",
    "hooks.list",
    "hooks.delete",
    "hooks.test",
    // token: no workspace role
    "tokens.mint_execution",
    "tokens.revoke_execution",
    "tokens.exchange",
    "tokens.spawn",
    "tokens.end_spawn",
    // R8.18 (Carbon MCP API 3.1.0)
    "tokens.renew",
];

/// Whether `tools/list` marks this tool as part of the Carbon MCP API.
pub fn is_marked(tool: &Value) -> bool {
    tool.pointer("/_meta")
        .and_then(|m| m.get(API_META_KEY))
        .is_some_and(|v| !v.is_null())
}

/// A tool as the API defines it: without the marker, and without `_meta`
/// when nothing else is left in it.
pub fn api_tool(tool: &Value) -> Value {
    let mut t = tool.clone();
    if let Some(obj) = t.as_object_mut() {
        let empty = match obj.get_mut("_meta").and_then(Value::as_object_mut) {
            Some(meta) => {
                meta.remove(API_META_KEY);
                meta.is_empty()
            }
            None => false,
        };
        if empty {
            obj.remove("_meta");
        }
    }
    t
}

/// A value with every object's keys sorted, at every depth.
pub fn sort_keys(v: &Value) -> Value {
    match v {
        Value::Object(m) => {
            let sorted: BTreeMap<&String, Value> =
                m.iter().map(|(k, v)| (k, sort_keys(v))).collect();
            let mut out = Map::new();
            for (k, v) in sorted {
                out.insert(k.clone(), v);
            }
            Value::Object(out)
        }
        Value::Array(a) => Value::Array(a.iter().map(sort_keys).collect()),
        other => other.clone(),
    }
}

/// Compact JSON with sorted keys, whatever order the map keeps.
pub fn compact(v: &Value) -> String {
    let mut out = String::new();
    write_compact(v, &mut out);
    out
}

fn write_compact(v: &Value, out: &mut String) {
    match v {
        Value::Object(m) => {
            let mut keys: Vec<&String> = m.keys().collect();
            keys.sort();
            out.push('{');
            for (i, k) in keys.into_iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                out.push_str(&Value::String(k.clone()).to_string());
                out.push(':');
                write_compact(&m[k], out);
            }
            out.push('}');
        }
        Value::Array(a) => {
            out.push('[');
            for (i, x) in a.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                write_compact(x, out);
            }
            out.push(']');
        }
        other => out.push_str(&other.to_string()),
    }
}

/// Pretty JSON with sorted keys, two-space indents and one final newline:
/// the bytes of a catalog file.
pub fn pretty(v: &Value) -> String {
    let mut out = String::new();
    write_pretty(v, 0, &mut out);
    out.push('\n');
    out
}

fn write_pretty(v: &Value, depth: usize, out: &mut String) {
    let pad = |d: usize, out: &mut String| out.push_str(&"  ".repeat(d));
    match v {
        Value::Object(m) if !m.is_empty() => {
            let mut keys: Vec<&String> = m.keys().collect();
            keys.sort();
            out.push_str("{\n");
            let n = keys.len();
            for (i, k) in keys.into_iter().enumerate() {
                pad(depth + 1, out);
                out.push_str(&Value::String(k.clone()).to_string());
                out.push_str(": ");
                write_pretty(&m[k], depth + 1, out);
                if i + 1 < n {
                    out.push(',');
                }
                out.push('\n');
            }
            pad(depth, out);
            out.push('}');
        }
        Value::Array(a) if !a.is_empty() => {
            out.push_str("[\n");
            for (i, x) in a.iter().enumerate() {
                pad(depth + 1, out);
                write_pretty(x, depth + 1, out);
                if i + 1 < a.len() {
                    out.push(',');
                }
                out.push('\n');
            }
            pad(depth, out);
            out.push(']');
        }
        other => out.push_str(&other.to_string()),
    }
}

fn sorted_by(items: &[Value], key: &str) -> Vec<Value> {
    let mut v: Vec<Value> = items.iter().map(sort_keys).collect();
    v.sort_by(|a, b| {
        let ka = a.get(key).and_then(Value::as_str).unwrap_or("");
        let kb = b.get(key).and_then(Value::as_str).unwrap_or("");
        ka.cmp(kb)
    });
    v
}

/// The hash of a catalog's surface: SHA-256 over the compact canonical JSON
/// of `{"prompts", "resources", "tools"}`.
pub fn surface_hash(catalog: &Value) -> String {
    let surface = json!({
        "prompts": catalog.get("prompts").cloned().unwrap_or(json!([])),
        "resources": catalog.get("resources").cloned().unwrap_or(json!({})),
        "tools": catalog.get("tools").cloned().unwrap_or(json!([])),
    });
    hex::encode(Sha256::digest(compact(&surface).as_bytes()))
}

/// What a server answered, before it is made canonical.
pub struct Captured {
    /// The `initialize` result.
    pub init: Value,
    /// Every tool `tools/list` answered, marked or not.
    pub tools: Vec<Value>,
}

/// The canonical catalog of what a server answered: the tools it marks as
/// the Carbon MCP API, each without the marker, and no resource or prompt.
pub fn build(c: &Captured) -> Value {
    let tools: Vec<Value> = c
        .tools
        .iter()
        .filter(|t| is_marked(t))
        .map(api_tool)
        .collect();
    let info = c.init.get("serverInfo").cloned().unwrap_or(json!({}));
    let advertised = crate::mcp::server_api_version(&c.init);
    let api_version = advertised
        .filter(|v| parse_semver(v).is_some())
        .map(|v| v.trim_start_matches('v').to_string());
    let mut catalog = json!({
        "format": FORMAT,
        "api_version": api_version,
        "protocol_version": c.init.get("protocolVersion").cloned().unwrap_or(Value::Null),
        "server": sort_keys(&info),
        "tools": sorted_by(&tools, "name"),
        "resources": {"resources": [], "templates": []},
        "prompts": [],
    });
    let hash = surface_hash(&catalog);
    catalog["catalog_sha256"] = json!(hash);
    sort_keys(&catalog)
}

/// The outcome of checking a catalog file offline.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Check {
    /// Problems that make the file wrong (exit 3).
    pub failures: Vec<String>,
    /// Facts worth saying that do not fail it.
    pub notes: Vec<String>,
}

/// How a catalog's surface differs from the Carbon MCP API this carbon
/// speaks: the SCM tools it lacks or adds, and any resource or prompt
/// (ADR-0009 D1). Empty when it is exactly the API.
pub fn api_surface_failures(v: &Value) -> Vec<String> {
    let mut out = Vec::new();
    let names: std::collections::BTreeSet<&str> = v
        .get("tools")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(|t| t.get("name").and_then(Value::as_str))
                .collect()
        })
        .unwrap_or_default();
    let missing: Vec<&str> = SCM_TOOLS
        .iter()
        .copied()
        .filter(|n| !names.contains(n))
        .collect();
    let extra: Vec<&str> = names
        .iter()
        .copied()
        .filter(|n| !SCM_TOOLS.contains(n))
        .collect();
    if !missing.is_empty() {
        out.push(format!(
            "lacks {} of the {} SCM tools of specification chapter 8.2: {}",
            missing.len(),
            SCM_TOOLS.len(),
            missing.join(", ")
        ));
    }
    if !extra.is_empty() {
        out.push(format!(
            "holds {} tool(s) the Carbon MCP API does not define (ADR-0009 D1): {}",
            extra.len(),
            extra.join(", ")
        ));
    }
    let nonempty = |p: &str| {
        v.pointer(p)
            .and_then(Value::as_array)
            .is_some_and(|a| !a.is_empty())
    };
    if nonempty("/resources/resources") || nonempty("/resources/templates") || nonempty("/prompts")
    {
        out.push(
            "holds resources or prompts; the Carbon MCP API defines none (ADR-0009 D1)".into(),
        );
    }
    out
}

/// Check a catalog file's bytes: format, canonical form, hash, that its
/// surface is exactly the Carbon MCP API (the SCM tools, ADR-0009 D1),
/// and that its `api_version` is `client`, the Carbon MCP API version this
/// carbon speaks (ADR-0004 D6). A catalog without an `api_version` passes
/// with a note: its server advertised none.
pub fn check(bytes: &str, client: &str) -> Check {
    let mut out = Check::default();
    let v: Value = match serde_json::from_str(bytes) {
        Ok(v) => v,
        Err(e) => {
            out.failures.push(format!("not JSON: {e}"));
            return out;
        }
    };
    if v.get("format").and_then(Value::as_str) != Some(FORMAT) {
        out.failures.push(format!(
            "format is {}, not {FORMAT}",
            v.get("format")
                .map(Value::to_string)
                .unwrap_or("absent".into())
        ));
        return out;
    }
    let want = surface_hash(&v);
    match v.get("catalog_sha256").and_then(Value::as_str) {
        Some(h) if h == want => {}
        Some(h) => out.failures.push(format!(
            "catalog_sha256 is {h}, but the catalog's surface hashes to {want}"
        )),
        None => out.failures.push("no catalog_sha256".into()),
    }
    let canonical = build_from_file(&v);
    if pretty(&canonical) != bytes {
        out.failures.push(
            "the file is not in canonical form (sorted keys and lists, two-space indent, one final newline); rewrite it with `carbon api catalog -o <file>`".into(),
        );
    }
    out.failures.extend(api_surface_failures(&v));
    match v.get("api_version").and_then(Value::as_str) {
        Some(a) if a == client => out.notes.push(format!("api_version {a} is the Carbon MCP API this carbon speaks")),
        Some(a) => out.failures.push(format!(
            "api_version is {a}, but this carbon speaks Carbon MCP API {client}"
        )),
        None => out.notes.push(format!(
            "no api_version: the server (serverInfo.version {}) advertised no Carbon MCP API version as its initialize _meta[\"carbon-scm.com/api\"] (carbon-scm ADR-0009 D2)",
            v.pointer("/server/version")
                .and_then(Value::as_str)
                .unwrap_or("nothing")
        )),
    }
    out
}

/// A file's catalog rebuilt into canonical form, for the byte comparison.
fn build_from_file(v: &Value) -> Value {
    let arr = |p: &str| {
        v.pointer(p)
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default()
    };
    let mut out = json!({
        "format": v.get("format").cloned().unwrap_or(Value::Null),
        "api_version": v.get("api_version").cloned().unwrap_or(Value::Null),
        "protocol_version": v.get("protocol_version").cloned().unwrap_or(Value::Null),
        "server": sort_keys(v.get("server").unwrap_or(&json!({}))),
        "tools": sorted_by(&arr("/tools").iter().map(api_tool).collect::<Vec<_>>(), "name"),
        "resources": {
            "resources": sorted_by(&arr("/resources/resources"), "uri"),
            "templates": sorted_by(&arr("/resources/templates"), "uriTemplate"),
        },
        "prompts": sorted_by(&arr("/prompts"), "name"),
    });
    out["catalog_sha256"] = v.get("catalog_sha256").cloned().unwrap_or(Value::Null);
    sort_keys(&out)
}

/// How two catalogs differ, tool by tool.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Diff {
    pub added: Vec<String>,
    pub removed: Vec<String>,
    /// Tools whose schema or description changed.
    pub changed: Vec<String>,
    /// The resources or prompts differ.
    pub other: Vec<String>,
}

impl Diff {
    pub fn is_empty(&self) -> bool {
        self.added.is_empty()
            && self.removed.is_empty()
            && self.changed.is_empty()
            && self.other.is_empty()
    }
}

fn by_name(v: &Value) -> BTreeMap<String, String> {
    v.get("tools")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(|t| {
                    t.get("name")
                        .and_then(Value::as_str)
                        .map(|n| (n.to_string(), compact(t)))
                })
                .collect()
        })
        .unwrap_or_default()
}

/// What changed from `old` to `new`.
pub fn diff(old: &Value, new: &Value) -> Diff {
    let (a, b) = (by_name(old), by_name(new));
    let mut d = Diff::default();
    for (name, body) in &b {
        match a.get(name) {
            None => d.added.push(name.clone()),
            Some(prev) if prev != body => d.changed.push(name.clone()),
            Some(_) => {}
        }
    }
    for name in a.keys() {
        if !b.contains_key(name) {
            d.removed.push(name.clone());
        }
    }
    for key in ["resources", "prompts"] {
        let x = old.get(key).map(compact).unwrap_or_default();
        let y = new.get(key).map(compact).unwrap_or_default();
        if x != y {
            d.other.push(key.to_string());
        }
    }
    d
}

// ------------------------------------------------------------------ breaking or compatible

/// A schema without its prose: `description`, `title` and `examples` at
/// every depth, which no client's call depends on.
fn without_prose(v: &Value) -> Value {
    match v {
        Value::Object(m) => Value::Object(
            m.iter()
                .filter(|(k, _)| !matches!(k.as_str(), "description" | "title" | "examples"))
                .map(|(k, v)| (k.clone(), without_prose(v)))
                .collect(),
        ),
        Value::Array(a) => Value::Array(a.iter().map(without_prose).collect()),
        other => other.clone(),
    }
}

/// Whether a changed argument schema still takes every value the old one
/// took (D2: a widening is MINOR, a narrowing MAJOR). Only the changes that
/// are plainly wider count: values added to an `enum`, a `type` that gained
/// a type, an upper bound raised or dropped, a lower bound lowered or
/// dropped. Anything else is a narrowing, or may be.
fn widens(old: &Value, new: &Value) -> bool {
    let (Some(a), Some(b)) = (old.as_object(), new.as_object()) else {
        return false;
    };
    let keys: BTreeSet<&String> = a.keys().chain(b.keys()).collect();
    keys.into_iter().all(|k| {
        let (x, y) = (a.get(k), b.get(k));
        if x == y {
            return true;
        }
        let num = |v: Option<&Value>| v.and_then(Value::as_f64);
        match k.as_str() {
            "enum" => match (x.and_then(Value::as_array), y.and_then(Value::as_array)) {
                (Some(xa), Some(ya)) => xa.iter().all(|v| ya.contains(v)),
                (Some(_), None) => true,
                _ => false,
            },
            "type" => {
                let set = |v: Option<&Value>| -> Option<BTreeSet<String>> {
                    match v? {
                        Value::String(s) => Some([s.clone()].into()),
                        Value::Array(a) => Some(
                            a.iter()
                                .filter_map(|t| t.as_str().map(str::to_owned))
                                .collect(),
                        ),
                        _ => None,
                    }
                };
                match (set(x), set(y)) {
                    (Some(xs), Some(ys)) => xs.is_subset(&ys),
                    (Some(_), None) => true,
                    _ => false,
                }
            }
            "maxLength" | "maximum" | "maxItems" | "exclusiveMaximum" => {
                y.is_none() || matches!((num(x), num(y)), (Some(p), Some(q)) if q >= p)
            }
            "minLength" | "minimum" | "minItems" | "exclusiveMinimum" => {
                y.is_none() || matches!((num(x), num(y)), (Some(p), Some(q)) if q <= p)
            }
            "pattern" | "format" => y.is_none(),
            _ => false,
        }
    })
}

/// What changed from one catalog to another, tool by tool and argument by
/// argument, each change marked breaking or compatible by ADR-0004 D2: a
/// removal or a narrowing is breaking (MAJOR); an addition, a widening, a
/// description is compatible (MINOR or PATCH).
pub fn compare(old: &Value, new: &Value) -> Vec<crate::surface::Change> {
    use crate::surface::Change;
    let tools = |v: &Value| -> BTreeMap<String, Value> {
        v.get("tools")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|t| t["name"].as_str().map(|n| (n.to_string(), api_tool(t))))
            .collect()
    };
    let (a, b) = (tools(old), tools(new));
    let mut out = Vec::new();
    for (name, n) in &b {
        let Some(o) = a.get(name) else {
            out.push(Change::new('+', name.clone(), false, "tool added"));
            continue;
        };
        let props = |t: &Value| -> BTreeMap<String, Value> {
            t["inputSchema"]["properties"]
                .as_object()
                .map(|m| m.iter().map(|(k, v)| (k.clone(), v.clone())).collect())
                .unwrap_or_default()
        };
        let required = |t: &Value| -> BTreeSet<String> {
            t["inputSchema"]["required"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|r| r.as_str().map(str::to_owned))
                .collect()
        };
        let (pa, pb) = (props(o), props(n));
        let (ra, rb) = (required(o), required(n));
        for (arg, schema) in &pb {
            let subject = format!("{name}.{arg}");
            match pa.get(arg) {
                None => {
                    let req = rb.contains(arg);
                    out.push(Change::new(
                        '+',
                        subject,
                        req,
                        if req {
                            "argument added, required"
                        } else {
                            "argument added, optional"
                        },
                    ));
                }
                Some(prev) => {
                    if !ra.contains(arg) && rb.contains(arg) {
                        out.push(Change::new('~', &subject, true, "argument now required"));
                    }
                    if ra.contains(arg) && !rb.contains(arg) {
                        out.push(Change::new(
                            '~',
                            &subject,
                            false,
                            "argument no longer required",
                        ));
                    }
                    if prev != schema {
                        let (x, y) = (without_prose(prev), without_prose(schema));
                        if x == y {
                            out.push(Change::new(
                                '~',
                                &subject,
                                false,
                                "argument description changed",
                            ));
                        } else if widens(&x, &y) {
                            out.push(Change::new('~', &subject, false, "argument schema widened"));
                        } else {
                            out.push(Change::new(
                                '~',
                                &subject,
                                true,
                                "argument schema narrowed or changed",
                            ));
                        }
                    }
                }
            }
        }
        for arg in pa.keys() {
            if !pb.contains_key(arg) {
                out.push(Change::new(
                    '-',
                    format!("{name}.{arg}"),
                    true,
                    "argument removed",
                ));
            }
        }
        let rest = |t: &Value| -> Value {
            let mut s = without_prose(&t["inputSchema"]);
            if let Some(m) = s.as_object_mut() {
                m.remove("properties");
                m.remove("required");
            }
            s
        };
        if rest(o) != rest(n) {
            out.push(Change::new('~', name.clone(), true, "input schema changed"));
        }
        if o.get("description") != n.get("description") {
            out.push(Change::new('~', name.clone(), false, "description changed"));
        }
        if o.get("annotations") != n.get("annotations") {
            out.push(Change::new('~', name.clone(), false, "annotations changed"));
        }
    }
    for name in a.keys() {
        if !b.contains_key(name) {
            out.push(Change::new('-', name.clone(), true, "tool removed"));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A server that marks every tool given as the API, and serves one vendor tool unmarked.
    fn captured(version: &str, tools: &[(&str, Value)]) -> Captured {
        let mut listed: Vec<Value> = tools
            .iter()
            .map(|(n, s)| json!({"name": n, "description": format!("{n}."), "inputSchema": s, "_meta": {API_META_KEY: version}}))
            .collect();
        listed.push(
            json!({"name": "vendor.thing", "description": "Not the API.", "inputSchema": {}}),
        );
        Captured {
            init: json!({"protocolVersion": "2025-11-25", "serverInfo": {"name": "s", "version": version}, "_meta": {API_META_KEY: version}}),
            tools: listed,
        }
    }

    /// The whole API: every SCM tool, with one schema.
    fn all_scm(version: &str) -> Captured {
        let tools: Vec<(&str, Value)> = SCM_TOOLS
            .iter()
            .map(|n| (*n, json!({"type": "object"})))
            .collect();
        captured(version, &tools)
    }

    #[test]
    fn scm_tools_are_named_once_each() {
        // Carbon MCP API 1.18.0 added tokens.exchange (Carbon Forge ADR-0227 D2).
        // The count is the list's own, never typed in (zaru ITEM-978).
        let set: std::collections::BTreeSet<&str> = SCM_TOOLS.iter().copied().collect();
        assert_eq!(set.len(), SCM_TOOLS.len());
        assert!(set.contains("tokens.exchange"));
    }

    #[test]
    fn only_marked_tools_are_captured_and_the_marker_is_not_in_the_hash() {
        let c = build(&captured("1.0.0", &[("trees.get", json!({}))]));
        let names: Vec<&str> = c["tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["name"].as_str().unwrap())
            .collect();
        assert_eq!(names, ["trees.get"]);
        assert!(c["tools"][0].get("_meta").is_none());
        assert_eq!(c["resources"], json!({"resources": [], "templates": []}));
        assert_eq!(c["prompts"], json!([]));
        // A marker beside other _meta keeps them.
        let t = api_tool(&json!({"name": "x", "_meta": {API_META_KEY: "1.0.0", "other": 1}}));
        assert_eq!(t["_meta"], json!({"other": 1}));
        // The same surface unmarked, read back from a file, hashes the same.
        let unmarked = json!({"tools": [{"name": "trees.get", "description": "trees.get.", "inputSchema": {}}], "prompts": [], "resources": {"resources": [], "templates": []}});
        assert_eq!(c["catalog_sha256"], json!(surface_hash(&unmarked)));
    }

    #[test]
    fn the_hash_is_carbon_scm_coms_and_carbon_forges_test_vector() {
        // The fixture of carbon-scm.com's scripts/sync-cli.test.mjs and of
        // Carbon Forge's surface.version.test.ts: all three compute this hash.
        let tool = |n: &str| json!({"name": n, "description": format!("{n}. Details: https://vendor.example/docs"), "inputSchema": {"type": "object"}});
        let mut approve = tool("lanes.approve");
        approve["_meta"] = json!({"other": 1});
        let surface = json!({
            "prompts": [],
            "resources": {"resources": [], "templates": []},
            "tools": [tool("archives.push"), tool("blobs.get"), approve, tool("lanes.land"), tool("tokens.mint_execution"), tool("tokens.revoke_execution"), tool("trees.get")],
        });
        assert_eq!(
            surface_hash(&surface),
            "d9809f8754b0810242a9863d2cff7ae9ebbc2dcf73abf3b0fd39f4ced3932732"
        );
    }

    #[test]
    fn check_refuses_a_catalog_that_is_not_the_api() {
        let mut c = build(&all_scm("1.0.0"));
        assert!(check(&pretty(&c), "1.0.0").failures.is_empty());
        c["tools"]
            .as_array_mut()
            .unwrap()
            .retain(|t| t["name"] != "hooks.test");
        c["tools"]
            .as_array_mut()
            .unwrap()
            .push(json!({"name": "pages.read"}));
        c["prompts"] = json!([{"name": "p"}]);
        c["catalog_sha256"] = json!(surface_hash(&c));
        let r = check(&pretty(&sort_keys(&c)), "1.0.0");
        assert!(
            r.failures.iter().any(
                |f| f.contains(&format!("lacks 1 of the {}", SCM_TOOLS.len()))
                    && f.contains("hooks.test")
            ),
            "{r:?}"
        );
        assert!(r.failures.iter().any(|f| f.contains("pages.read")), "{r:?}");
        assert!(
            r.failures
                .iter()
                .any(|f| f.contains("resources or prompts")),
            "{r:?}"
        );
    }

    #[test]
    fn the_same_surface_in_any_order_is_the_same_bytes() {
        let a = build(&captured(
            "1.0.0",
            &[
                (
                    "trees.get",
                    json!({"type": "object", "properties": {"b": {}, "a": {}}}),
                ),
                ("blobs.get", json!({"type": "object"})),
            ],
        ));
        let b = build(&captured(
            "1.0.0",
            &[
                ("blobs.get", json!({"type": "object"})),
                (
                    "trees.get",
                    json!({"properties": {"a": {}, "b": {}}, "type": "object"}),
                ),
            ],
        ));
        assert_eq!(pretty(&a), pretty(&b));
        assert_eq!(a["tools"][0]["name"], "blobs.get");
        assert_eq!(
            a["tools"].as_array().unwrap().len(),
            2,
            "the unmarked vendor tool is not captured"
        );
        assert!(pretty(&a).ends_with("}\n"));
        assert!(pretty(&a).starts_with("{\n  \"api_version\": \"1.0.0\",\n"));
    }

    #[test]
    fn the_hash_names_the_surface_not_the_version() {
        let tools = [("trees.get", json!({"type": "object"}))];
        let a = build(&captured("1.0.0", &tools));
        let b = build(&captured("1.0.1", &tools));
        assert_eq!(a["catalog_sha256"], b["catalog_sha256"]);
        let c = build(&captured(
            "1.0.0",
            &[("trees.get", json!({"type": "array"}))],
        ));
        assert_ne!(a["catalog_sha256"], c["catalog_sha256"]);
        assert_eq!(a["catalog_sha256"].as_str().unwrap().len(), 64);
    }

    #[test]
    fn the_api_version_is_the_initialize_meta_not_server_info() {
        // carbon-scm ADR-0009, Update of 2026-12-20: serverInfo is the
        // implementer's own; the API version is _meta["carbon-scm.com/api"].
        let mut c = all_scm("4.0.0");
        c.init = json!({"protocolVersion": "2025-11-25", "serverInfo": {"name": "carbon-forge", "version": "1.0.0"}, "_meta": {API_META_KEY: "4.0.0"}});
        let cat = build(&c);
        assert_eq!(cat["api_version"], "4.0.0");
        assert_eq!(cat["server"]["version"], "1.0.0");
        c.init = json!({"protocolVersion": "2025-11-25", "serverInfo": {"name": "old", "version": "4.0.0"}});
        assert!(build(&c)["api_version"].is_null());
    }

    #[test]
    fn a_git_sha_is_not_an_api_version() {
        let c = build(&all_scm("61e6a997c45ecbeda3c339d171ede20506db0e65"));
        assert!(c["api_version"].is_null());
        assert_eq!(
            c["server"]["version"],
            "61e6a997c45ecbeda3c339d171ede20506db0e65"
        );
        let r = check(&pretty(&c), "1.0.0");
        assert!(r.failures.is_empty(), "{r:?}");
        assert!(r.notes[0].contains("no api_version"));
    }

    #[test]
    fn check_refuses_another_version_a_wrong_hash_and_a_rewritten_file() {
        let c = build(&all_scm("1.1.0"));
        let text = pretty(&c);
        assert!(check(&text, "1.1.0").failures.is_empty());
        assert!(check(&text, "1.0.0").failures[0].contains("speaks Carbon MCP API 1.0.0"));

        let mut tampered = c.clone();
        tampered["tools"][0]["description"] = json!("changed");
        let r = check(&pretty(&tampered), "1.1.0");
        assert!(r.failures[0].contains("catalog_sha256"), "{r:?}");

        let r = check(&serde_json::to_string(&c).unwrap(), "1.1.0");
        assert!(r.failures[0].contains("canonical form"), "{r:?}");
    }

    #[test]
    fn diff_names_added_removed_and_changed_tools() {
        let old = build(&captured(
            "1.0.0",
            &[("a.x", json!({})), ("b.x", json!({})), ("c.x", json!({}))],
        ));
        let new = build(&captured(
            "1.1.0",
            &[
                ("a.x", json!({})),
                ("c.x", json!({"type": "object"})),
                ("d.x", json!({})),
            ],
        ));
        let d = diff(&old, &new);
        assert_eq!(d.added, ["d.x"]);
        assert_eq!(d.removed, ["b.x"]);
        assert_eq!(d.changed, ["c.x"]);
        assert!(d.other.is_empty());
        assert!(diff(&old, &old).is_empty());
    }
}
