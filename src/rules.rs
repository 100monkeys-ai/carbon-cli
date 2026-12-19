//! Path rule conflicts (carbon-scm ADR-0012 D3, Carbon SCM 5.9.1): a lane's
//! `rule_conflicts`, which refuse its landing as conflicts do, and its
//! `rule_warnings`, another open lane taking the same key, shown wherever
//! the CLI shows conflicts. A server that predates path rules (Carbon MCP API
//! 2.0.0) sends neither field, and every rendering here is then empty, so
//! the same build works against either.

use serde_json::Value;

use crate::output;

/// The fields a rule conflict answer carries.
const RULE_KEYS: [&str; 2] = ["rule_conflicts", "rule_warnings"];

fn list<'a>(v: &'a Value, key: &str) -> &'a [Value] {
    v.get(key)
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[])
}

/// True when the answer names a rule conflict, which refuses a landing.
pub fn has_rule_conflict(v: &Value) -> bool {
    !list(v, "rule_conflicts").is_empty()
}

/// One entry's sentence: the server's own, or, from a server that sends
/// none, one built from its fields naming both paths.
fn sentence(c: &Value) -> String {
    if let Some(s) = c.get("sentence").and_then(Value::as_str) {
        return s.to_string();
    }
    let f = |k: &str| output::field(c, k);
    let rule = c.get("rule").cloned().unwrap_or(Value::Null);
    let other = c.get("other").cloned().unwrap_or(Value::Null);
    let where_ = match other.get("lane") {
        Some(lane) if !lane.is_null() => format!("lane {}", output::field(lane, "label")),
        _ => "the trunk".to_string(),
    };
    format!(
        "Path rule line {} of .path-rules: {}/{} takes key \"{}\", which {} holds at {}/{}.",
        output::field(&rule, "line"),
        f("tree"),
        f("path"),
        f("key"),
        where_,
        f("tree"),
        output::field(&other, "path"),
    )
}

/// `rule conflict: <sentence>` and `rule warning: <sentence>` lines, or ""
/// when the answer names none.
pub fn lines(v: &Value) -> String {
    let mut out = String::new();
    for c in list(v, "rule_conflicts") {
        out.push_str(&format!("rule conflict: {}\n", sentence(c)));
    }
    for w in list(v, "rule_warnings") {
        out.push_str(&format!("rule warning: {}\n", sentence(w)));
    }
    out
}

/// `output::summary` with the rule conflicts and warnings as sentences in
/// place of their JSON. An answer without them renders as `summary` does.
pub fn summary(v: &Value) -> String {
    let Some(obj) = v.as_object() else {
        return output::summary(v);
    };
    if !RULE_KEYS.iter().any(|k| obj.contains_key(*k)) {
        return output::summary(v);
    }
    let mut rest = obj.clone();
    for k in RULE_KEYS {
        rest.remove(k);
    }
    let mut out = output::summary(&Value::Object(rest));
    if !out.is_empty() && !out.ends_with('\n') {
        out.push('\n');
    }
    let rules = lines(v);
    if rules.is_empty() {
        out.push_str("rule_conflicts: (none)\n");
    } else {
        out.push_str(&rules);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const SENTENCE: &str = "Path rule line 5 of .path-rules (glob db/migrations/*.sql, key ^db/migrations/(\\d{4})_, unique): repos/nn/db/migrations/0185_a.sql takes key \"0185\", which the trunk holds at repos/nn/db/migrations/0185_b.sql (tree revision 41).";

    fn conflict() -> Value {
        json!({
            "tree": "repos/nn",
            "rule": {"line": 5, "glob": "db/migrations/*.sql", "key": "^db/migrations/(\\d{4})_"},
            "key": "0185",
            "path": "db/migrations/0185_a.sql",
            "other": {"path": "db/migrations/0185_b.sql", "trunk_revision_id": 41},
            "sentence": SENTENCE
        })
    }

    #[test]
    fn shows_each_rule_conflict_and_warning_by_its_sentence() {
        let warning = json!({
            "tree": "repos/nn", "rule": {"line": 5}, "key": "0186",
            "path": "db/migrations/0186_a.sql",
            "other": {"path": "db/migrations/0186_b.sql", "lane": {"lane_id": "l2", "label": "other", "owner_id": null}},
            "sentence": "Path rule line 5 of .path-rules (glob g, key k, unique): repos/nn/db/migrations/0186_a.sql takes key \"0186\", which lane other adds at repos/nn/db/migrations/0186_b.sql."
        });
        let v = json!({"label": "add-0185", "landable": false, "conflicts": [],
                       "rule_conflicts": [conflict()], "rule_warnings": [warning]});
        let out = summary(&v);
        assert!(out.contains("landable: false\n"), "{out}");
        assert!(
            out.contains(&format!("rule conflict: {SENTENCE}\n")),
            "{out}"
        );
        assert!(out.contains("rule warning: Path rule line 5"), "{out}");
        assert!(!out.contains("\"rule_conflicts\""), "{out}");
        assert!(has_rule_conflict(&v));
    }

    #[test]
    fn names_both_paths_when_the_server_sends_no_sentence() {
        let mut c = conflict();
        c.as_object_mut().unwrap().remove("sentence");
        let v = json!({"rule_conflicts": [c]});
        assert_eq!(
            lines(&v),
            "rule conflict: Path rule line 5 of .path-rules: repos/nn/db/migrations/0185_a.sql takes key \"0185\", which the trunk holds at repos/nn/db/migrations/0185_b.sql.\n"
        );
    }

    /// Carbon MCP API 2.0.0 sends no rule fields: the rendering is summary's.
    #[test]
    fn renders_an_answer_without_rule_fields_as_summary_does() {
        let v = json!({"label": "x", "landable": true, "conflicts": []});
        assert_eq!(summary(&v), output::summary(&v));
        assert!(!has_rule_conflict(&v));
        assert_eq!(lines(&v), "");
        let clean = json!({"label": "x", "rule_conflicts": [], "rule_warnings": []});
        assert!(summary(&clean).contains("rule_conflicts: (none)\n"));
    }
}
