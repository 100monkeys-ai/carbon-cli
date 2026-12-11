//! The Carbon MCP API catalog as canonical JSON (ADR-0004 D6).
//!
//! A catalog is what a server serves at its MCP endpoint: the `initialize`
//! answer's protocol version and `serverInfo`, every tool `tools/list` names
//! with its schemas, the resources and resource templates, and the prompts.
//! `carbon api catalog` captures it; this module gives it one canonical
//! form, so that two captures of the same catalog are the same bytes and
//! the same `catalog_sha256`:
//!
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
//! calling token may see: capture with a token that holds every tool.

use std::collections::BTreeMap;

use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

use crate::mcp::parse_semver;

/// The catalog format this crate writes and reads.
pub const FORMAT: &str = "carbon-mcp-catalog/1";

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
    pub tools: Vec<Value>,
    pub resources: Vec<Value>,
    pub resource_templates: Vec<Value>,
    pub prompts: Vec<Value>,
}

/// The canonical catalog of what a server answered.
pub fn build(c: &Captured) -> Value {
    let info = c.init.get("serverInfo").cloned().unwrap_or(json!({}));
    let advertised = info.get("version").and_then(Value::as_str);
    let api_version = advertised
        .filter(|v| parse_semver(v).is_some())
        .map(|v| v.trim_start_matches('v').to_string());
    let mut catalog = json!({
        "format": FORMAT,
        "api_version": api_version,
        "protocol_version": c.init.get("protocolVersion").cloned().unwrap_or(Value::Null),
        "server": sort_keys(&info),
        "tools": sorted_by(&c.tools, "name"),
        "resources": {
            "resources": sorted_by(&c.resources, "uri"),
            "templates": sorted_by(&c.resource_templates, "uriTemplate"),
        },
        "prompts": sorted_by(&c.prompts, "name"),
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

/// Check a catalog file's bytes: format, canonical form, hash, and that
/// its `api_version` is `client`, the Carbon MCP API version this carbon
/// speaks (ADR-0004 D6). A catalog without an
/// `api_version` passes with a note: its server advertised none.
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
    match v.get("api_version").and_then(Value::as_str) {
        Some(a) if a == client => out.notes.push(format!("api_version {a} is the Carbon MCP API this carbon speaks")),
        Some(a) => out.failures.push(format!(
            "api_version is {a}, but this carbon speaks Carbon MCP API {client}"
        )),
        None => out.notes.push(format!(
            "no api_version: the server advertised {} as serverInfo.version, not a Carbon MCP API version (ADR-0004 D3 pending)",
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
        "tools": sorted_by(&arr("/tools"), "name"),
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

#[cfg(test)]
mod tests {
    use super::*;

    fn captured(version: &str, tools: &[(&str, Value)]) -> Captured {
        Captured {
            init: json!({"protocolVersion": "2025-11-25", "serverInfo": {"name": "s", "version": version}}),
            tools: tools
                .iter()
                .map(|(n, s)| json!({"name": n, "description": format!("{n}."), "inputSchema": s}))
                .collect(),
            resources: vec![],
            resource_templates: vec![
                json!({"uriTemplate": "nn://b", "name": "b"}),
                json!({"name": "a", "uriTemplate": "nn://a"}),
            ],
            prompts: vec![],
        }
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
        assert_eq!(a["resources"]["templates"][0]["name"], "a");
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
    fn a_git_sha_is_not_an_api_version() {
        let c = build(&captured("61e6a997c45ecbeda3c339d171ede20506db0e65", &[]));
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
        let c = build(&captured("1.1.0", &[("a.b", json!({}))]));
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
