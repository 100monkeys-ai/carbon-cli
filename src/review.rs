//! `carbon lane review` (carbon-scm ADR-0007 D3): a lane's conflicts and the
//! patches the trunk moved under, each with the changesets that moved it
//! (their intents) and the trunk's diff, as `lanes.conflicts` with
//! `include_moved` answers them, each conflict with the trunk revision it was
//! read at (Carbon MCP API 2.0.0).

use serde_json::Value;

fn s<'a>(v: &'a Value, k: &str) -> &'a str {
    v.get(k).and_then(Value::as_str).unwrap_or("")
}

/// True when any item is a conflict rather than a move, or the lane has a
/// path rule conflict (carbon-scm ADR-0012 D3).
pub fn has_conflict(v: &Value) -> bool {
    items(v).iter().any(|i| !is_moved(i)) || crate::rules::has_rule_conflict(v)
}

fn items(v: &Value) -> Vec<Value> {
    v.get("conflicts")
        .or_else(|| v.get("items"))
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default()
}

fn is_moved(i: &Value) -> bool {
    i.get("moved").and_then(Value::as_bool).unwrap_or(false)
}

fn short(id: &str) -> &str {
    id.get(..8).unwrap_or(id)
}

fn changesets(i: &Value) -> Vec<Value> {
    let mut out = Vec::new();
    for side in ["text", "substrate"] {
        if let Some(a) = i
            .get(side)
            .and_then(|x| x.get("changesets"))
            .and_then(Value::as_array)
        {
            out.extend(a.iter().cloned());
        }
    }
    out
}

fn diffs(i: &Value) -> Vec<String> {
    let mut out = Vec::new();
    let Some(sub) = i.get("substrate").filter(|x| !x.is_null()) else {
        // A page or atom: each moved section, the trunk's text now.
        if let Some(secs) = i
            .get("text")
            .and_then(|t| t.get("sections"))
            .and_then(Value::as_array)
        {
            for sec in secs {
                let base = sec
                    .get("base")
                    .and_then(|b| b.get("md"))
                    .and_then(Value::as_str);
                let now = sec
                    .get("trunk")
                    .and_then(|t| t.get("md"))
                    .and_then(Value::as_str);
                if base == now {
                    continue;
                }
                let mut d = format!("section \"{}\"\n", s(sec, "heading"));
                for l in base.unwrap_or("").lines() {
                    d.push_str(&format!("-{l}\n"));
                }
                for l in now.unwrap_or("").lines() {
                    d.push_str(&format!("+{l}\n"));
                }
                out.push(d);
            }
        }
        return out;
    };
    for key in ["trunk_diff", "unified_diff"] {
        match sub.get(key) {
            Some(Value::String(d)) if !d.is_empty() => {
                out.push(d.clone());
                break;
            }
            Some(Value::Array(a)) if !a.is_empty() => {
                for d in a {
                    match d {
                        Value::String(t) => out.push(t.clone()),
                        other => {
                            let t = other
                                .get("diff")
                                .or_else(|| other.get("unified_diff"))
                                .and_then(Value::as_str)
                                .unwrap_or("");
                            out.push(t.to_string());
                        }
                    }
                }
                break;
            }
            _ => {}
        }
    }
    out
}

/// The human rendering.
pub fn render(v: &Value, with_diff: bool) -> String {
    let all = items(v);
    // carbon-scm ADR-0012 D3: the lane's path rule conflicts and warnings, first.
    let rules = crate::rules::lines(v);
    if all.is_empty() {
        let clean = format!(
            "lane {}: nothing is in conflict, and the trunk has not moved under any patch",
            s(v, "label")
        );
        return if rules.is_empty() {
            clean
        } else {
            format!(
                "lane {}: no patch is in conflict, and the trunk has not moved under any patch\n{rules}",
                s(v, "label")
            )
        };
    }
    let moved = all.iter().filter(|i| is_moved(i)).count();
    let mut out = format!(
        "lane {}: {} in conflict, {} moved under\n",
        s(v, "label"),
        all.len() - moved,
        moved
    );
    out.push_str(&rules);
    for i in &all {
        let p = i.get("patch").cloned().unwrap_or(Value::Null);
        out.push_str(&format!(
            "\npatch {}  {} {}\n  intent: {}\n",
            p.get("sequence").map(|x| x.to_string()).unwrap_or_default(),
            s(&p, "kind"),
            s(&p, "path"),
            s(&p, "intent")
        ));
        if is_moved(i) {
            out.push_str("  moved under: the trunk changed this since the patch was taken\n");
        } else {
            // Carbon MCP API 2.0.0: the trunk revision this conflict was read
            // at, which a resolution computed from it names as
            // `computed_against` (null when the trunk held none).
            if let Some(rev) = i.get("trunk_revision_id") {
                let (at, sent) = match rev {
                    Value::Null => ("none".to_string(), "null".to_string()),
                    other => (other.to_string(), other.to_string()),
                };
                out.push_str(&format!(
                    "  read at trunk revision {at}: resolve with computed_against {sent}\n"
                ));
            }
            for c in i
                .get("conflicts")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
            {
                let at = c
                    .get("entry")
                    .and_then(Value::as_str)
                    .map(|e| format!(" entry \"{e}\""))
                    .or_else(|| {
                        c.get("section")
                            .and_then(|x| x.get("heading"))
                            .and_then(Value::as_str)
                            .map(|h| format!(" section \"{h}\""))
                    })
                    .unwrap_or_default();
                out.push_str(&format!("  conflict: {}{at}\n", s(c, "reason")));
            }
        }
        let cs = changesets(i);
        if cs.is_empty() {
            out.push_str("  changesets since its base: (none recorded)\n");
        } else {
            out.push_str("  changesets since its base:\n");
            for c in cs {
                let when = s(&c, "created_at");
                let lane = c
                    .get("lane_label")
                    .or_else(|| c.get("lane"))
                    .and_then(Value::as_str)
                    .map(|l| format!("  (lane {l})"))
                    .unwrap_or_default();
                out.push_str(&format!(
                    "    {}  {}  {}  {}{lane}\n",
                    short(s(&c, "changeset_id")),
                    when.get(..16).unwrap_or(when),
                    short(s(&c, "actor_id")),
                    s(&c, "intent")
                ));
            }
        }
        if with_diff {
            for d in diffs(i) {
                for l in d.trim_end().lines() {
                    out.push_str(&format!("    {l}\n"));
                }
            }
        }
    }
    if v.get("has_more").and_then(Value::as_bool).unwrap_or(false) {
        out.push_str(&format!(
            "\n(more: --offset {})\n",
            v.get("next_offset")
                .map(|x| x.to_string())
                .unwrap_or_else(|| (all.len()).to_string())
        ));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn renders_moved_and_conflict() {
        let v = json!({"label": "feat/b", "conflicts": [
            {"patch": {"sequence": 1, "kind": "tree", "path": "repos/app", "intent": "extend timeout"},
             "conflicts": [], "moved": true,
             "substrate": {"changesets": [{"changeset_id": "abcdef0123", "intent": "lane feat/a: shorten timeout", "actor_id": "u1234567890", "created_at": "2026-12-11T19:01:00Z"}],
                           "trunk_diff": "--- a/src/s.ts\n+++ b/src/s.ts\n-15\n+10\n"}},
            {"patch": {"sequence": 2, "kind": "tree", "path": "repos/app", "intent": "docs"},
             "conflicts": [{"reason": "no_match", "entry": "src/s.ts"}], "moved": false}
        ]});
        let out = render(&v, true);
        assert!(out.contains("1 in conflict, 1 moved under"), "{out}");
        assert!(out.contains("lane feat/a: shorten timeout"), "{out}");
        assert!(out.contains("+10"), "{out}");
        assert!(
            out.contains("conflict: no_match entry \"src/s.ts\""),
            "{out}"
        );
        assert!(has_conflict(&v));
        assert!(!render(&v, false).contains("+10"));
        let clean = json!({"label": "x", "conflicts": []});
        assert!(!has_conflict(&clean));
        assert!(render(&clean, true).contains("has not moved"));
    }

    /// carbon-scm ADR-0012 D3: a path rule conflict is shown, and is a conflict.
    #[test]
    fn shows_a_rule_conflict_and_counts_it_as_a_conflict() {
        let v = json!({"label": "add-0185", "conflicts": [], "rule_conflicts": [
            {"tree": "repos/nn", "path": "db/migrations/0185_a.sql", "key": "0185",
             "rule": {"line": 5}, "other": {"path": "db/migrations/0185_b.sql", "trunk_revision_id": 41},
             "sentence": "Path rule line 5 of .path-rules (glob g, key k, unique): repos/nn/db/migrations/0185_a.sql takes key \"0185\", which the trunk holds at repos/nn/db/migrations/0185_b.sql (tree revision 41)."}
        ], "rule_warnings": []});
        let out = render(&v, true);
        assert!(out.contains("no patch is in conflict"), "{out}");
        assert!(out.contains("rule conflict: Path rule line 5"), "{out}");
        assert!(has_conflict(&v));
    }

    /// Carbon MCP API 2.0.0: each conflict names the trunk revision it was
    /// read at, the `computed_against` a resolution computed from it sends.
    #[test]
    fn names_the_trunk_revision_each_conflict_was_read_at() {
        let v = json!({"label": "feat/b", "conflicts": [
            {"patch": {"sequence": 2, "kind": "tree", "path": "repos/app", "intent": "docs"},
             "conflicts": [{"reason": "no_match", "entry": "src/s.ts"}], "moved": false,
             "trunk_revision_id": 7741}
        ]});
        let out = render(&v, true);
        assert!(
            out.contains("  read at trunk revision 7741: resolve with computed_against 7741\n"),
            "{out}"
        );
        let none = json!({"label": "feat/b", "conflicts": [
            {"patch": {"sequence": 1, "kind": "page", "path": "notes/new", "intent": "new"},
             "conflicts": [{"reason": "entity_gone"}], "moved": false,
             "trunk_revision_id": null}
        ]});
        let out = render(&none, true);
        assert!(
            out.contains("  read at trunk revision none: resolve with computed_against null\n"),
            "{out}"
        );
    }
}
