//! The releases of a code tree as text (Carbon SCM 6.8, carbon-scm ADR-0025):
//! each by its tree and its number, how it stands, and what it waits for.

use serde_json::Value;

use crate::output::{self, field};

fn items<'a>(v: &'a Value, key: &str) -> &'a [Value] {
    v.get(key)
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default()
}

/// A time to the minute, as `2027-01-01 10:00`.
fn minute(at: &str) -> String {
    at.get(..16).unwrap_or(at).replace('T', " ")
}

/// The label of the lane a fix goes on; None when the release is no open candidate.
pub fn open_lane(release: &Value) -> Option<&str> {
    if field(release, "status") != "candidate" {
        return None;
    }
    release.pointer("/lane/label")?.as_str()
}

/// What one wait is for (R6.53). A tree the reader may not read has no name.
fn waited_for(wait: &Value) -> String {
    let kind = field(wait, "kind");
    let known = match kind.as_str() {
        "ci" => "CI",
        "approval" => "an approval",
        "landing" => "its fixes to land",
        "page" => "the release rules page",
        "paused" => "the releases to be resumed",
        _ => "",
    };
    if !known.is_empty() {
        return known.to_string();
    }
    match field(wait, "tree") {
        tree if tree.is_empty() => "a tree you cannot read".to_string(),
        tree => tree,
    }
}

/// How a release stands, in words.
pub fn standing(release: &Value) -> String {
    let standing = field(release, "standing");
    let words = match standing.as_str() {
        "failed" => "CI failed",
        "testing" => "waiting for CI",
        "push_failed" => "push failed",
        "deploy_failed" => "deploy failed",
        "pushed" => "released and pushed",
        "waiting" => {
            let waits: Vec<String> = items(release, "waiting_for")
                .iter()
                .map(waited_for)
                .collect();
            if waits.is_empty() {
                "passed CI, not released yet"
            } else {
                return format!("waiting for {}", waits.join(" and "));
            }
        }
        other => other,
    };
    words.to_string()
}

/// A release is never named without its tree.
fn name(release: &Value) -> String {
    format!(
        "{}, release {}",
        field(release, "tree_path"),
        field(release, "number")
    )
}

fn one(r: &Value) -> String {
    let mut out = format!("{}: {}\n", name(r), standing(r));
    for (label, key) in [
        ("prepared", "prepared_at"),
        ("released", "released_at"),
        ("point", "point"),
        ("base revision", "base_revision_id"),
        ("content", "content_hash"),
    ] {
        let value = field(r, key);
        if value.is_empty() {
            continue;
        }
        let value = if key.ends_with("_at") {
            minute(&value)
        } else {
            value
        };
        out.push_str(&format!("{label}: {value}\n"));
    }
    if let Some(lane) = r.get("lane").filter(|l| l.is_object()) {
        let (label, status) = (field(lane, "label"), field(lane, "status"));
        out.push_str(&format!("lane: {label} ({status})\n"));
    }
    if let Some(ci) = r.get("ci").filter(|c| c.is_object()) {
        let ended = match field(ci, "conclusion") {
            c if c.is_empty() => field(ci, "status"),
            c => c,
        };
        let url = field(ci, "html_url");
        let line = format!("CI: {} {ended} {url}", field(ci, "pipeline"));
        out.push_str(line.trim_end());
        out.push('\n');
    }
    for wait in items(r, "waiting_for") {
        let why = match field(wait, "text") {
            text if text.is_empty() => waited_for(wait),
            text => text,
        };
        out.push_str(&format!("waits for: {why}\n"));
    }
    if let Some(n) = r.pointer("/behind/count").and_then(Value::as_u64) {
        out.push_str(&format!("landed since and not in it: {n}\n"));
    }
    for ended in ["abandoned", "withdrawn"] {
        if let Some(e) = r.get(ended).filter(|e| e.is_object()) {
            out.push_str(&format!("{ended}: {}\n", field(e, "reason")));
        }
    }
    if let Some(landing) = r.get("landing").filter(|l| l.is_object()) {
        let status = field(landing, "status").replace('_', " ");
        out.push_str(&format!("its fixes on the trunk: {status}\n"));
    }
    let fixes = items(r, "fixes");
    if !fixes.is_empty() {
        out.push_str("fixes:\n");
    }
    for fix in fixes {
        let intent = match field(fix, "intent") {
            i if i.is_empty() => "no intent".to_string(),
            i => i,
        };
        out.push_str(&format!("  {}  {intent}\n", field(fix, "sequence")));
    }
    let notes = field(r, "notes");
    if !notes.is_empty() {
        out.push_str(&format!("\n{notes}\n"));
    }
    out
}

/// One release whole, or each release of an act that made several.
pub fn report(v: &Value) -> String {
    if v.get("number").is_some() {
        return one(v);
    }
    match items(v, "releases") {
        [] => output::summary(v),
        made => made.iter().map(one).collect::<Vec<_>>().join("\n"),
    }
}

/// A cut in a tree's history (R6.62).
fn cut_line(cut: &Value) -> String {
    let pushed = cut.get("pushed").and_then(Value::as_bool) == Some(true);
    let state = match field(cut, "note") {
        note if note.is_empty() && pushed => "pushed".to_string(),
        note if note.is_empty() => "not pushed".to_string(),
        note => note,
    };
    format!(
        "cut {} at revision {}: {state}",
        field(cut, "name"),
        field(cut, "revision_id")
    )
}

/// The list, one line each, newest first. With a tree's cuts, a line marks
/// when its releases began.
pub fn list(v: &Value) -> String {
    let mut out = String::new();
    let malformed = field(v, "rules_malformed");
    if !malformed.is_empty() {
        out.push_str(&format!("{malformed}\n"));
    }
    if let Some(paused) = v.get("paused").filter(|p| p.is_object()) {
        out.push_str(&format!("paused: {}\n", field(paused, "reason")));
    }
    let entries = items(v, "releases");
    if entries.is_empty() {
        out.push_str("(no releases)\n");
    }
    let is_cut = |e: &Value| field(e, "kind") == "cut";
    let mut began = match items(v, "trees") {
        [tree] if entries.iter().any(is_cut) => field(tree, "listed_at"),
        _ => String::new(),
    };
    for e in entries {
        let (at, line) = if is_cut(e) {
            (field(e, "at"), cut_line(e))
        } else {
            let line = format!("{}: {}", name(e), standing(e));
            (field(e, "prepared_at"), line)
        };
        if !began.is_empty() && at < began {
            out.push_str(&format!("{}  releases began\n", minute(&began)));
            began.clear();
        }
        out.push_str(&format!("{}  {line}\n", minute(&at)));
    }
    let next = field(v, "next_offset");
    if !next.is_empty() {
        out.push_str(&format!("more: --offset {next}\n"));
    }
    out
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    /// Every standing of R6.41 in words, and a wait by what it waits for.
    #[test]
    fn a_standing_is_said_in_words() {
        let of = |standing_now: &str, waits: Value| {
            standing(&json!({"standing": standing_now, "waiting_for": waits}))
        };
        for (stands, words) in [
            ("paused", "paused"),
            ("failed", "CI failed"),
            ("testing", "waiting for CI"),
            ("waiting", "passed CI, not released yet"),
            ("withdrawn", "withdrawn"),
            ("push_failed", "push failed"),
            ("deploy_failed", "deploy failed"),
            ("pushed", "released and pushed"),
            ("released", "released"),
            ("abandoned", "abandoned"),
        ] {
            assert_eq!(of(stands, json!([])), words, "{stands}");
        }
        let waits = json!([{"kind": "group", "tree": "repos/server"}, {"kind": "approval"}]);
        assert_eq!(
            of("waiting", waits),
            "waiting for repos/server and an approval"
        );
        assert_eq!(
            of("waiting", json!([{"kind": "order", "tree": null}])),
            "waiting for a tree you cannot read"
        );
    }

    /// A tree's cuts stand beside its releases, and the day releases began
    /// between them.
    #[test]
    fn the_history_marks_when_releases_began() {
        let text = list(&json!({
            "releases": [
                {"kind": "cut", "name": "v3", "revision_id": "9", "pushed": false,
                 "note": "sealed, not pushed: this tree is published by its releases",
                 "at": "2027-01-03T10:00:00.000Z"},
                {"kind": "release", "tree_path": "docs", "number": 1, "standing": "released",
                 "prepared_at": "2027-01-02T10:00:00.000Z"},
                {"kind": "cut", "name": "v2", "revision_id": "7", "pushed": true, "note": null,
                 "at": "2026-12-30T10:00:00.000Z"},
            ],
            "trees": [{"tree_path": "docs", "listed_at": "2027-01-01T08:00:00.000Z"}],
            "next_offset": 3,
        }));
        assert_eq!(
            text,
            "2027-01-03 10:00  cut v3 at revision 9: sealed, not pushed: this tree is published by its releases\n\
             2027-01-02 10:00  docs, release 1: released\n\
             2027-01-01 08:00  releases began\n\
             2026-12-30 10:00  cut v2 at revision 7: pushed\n\
             more: --offset 3\n"
        );
    }

    /// A trial run answers no release, and is shown as it is.
    #[test]
    fn what_is_no_release_is_shown_as_it_is() {
        assert_eq!(
            report(&json!({"dry_run": true})),
            output::summary(&json!({"dry_run": true}))
        );
        assert!(open_lane(&json!({"status": "abandoned", "lane": {"label": "x"}})).is_none());
    }
}
