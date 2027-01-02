//! Following a pushed cut to its end: the Actions runs on its tree's remote,
//! read through `archives.deploy_status` until every run has finished.
//!
//! Publishing stays three explicit calls (render, push, and this read); this
//! module only reads. It never pushes, re-renders or retries a deploy.

use std::time::Duration;

use anyhow::{Result, bail};
use serde_json::Value;

use crate::output::field;

/// How long a cut whose push is done may show no runs at all before the watch
/// gives up on it: the remote may have no workflow for it.
pub const DEFAULT_NO_RUNS_GRACE: Duration = Duration::from_secs(180);
/// How long a whole watch may take.
pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(30 * 60);
/// How often to read the deploy status.
pub const DEFAULT_INTERVAL: Duration = Duration::from_secs(5);

/// Parse `500ms`, `90s`, `30m`, `1h` or a bare number of seconds.
pub fn parse_duration(raw: &str) -> Result<Duration> {
    let s = raw.trim();
    let (num, unit) = match s.find(|c: char| !c.is_ascii_digit()) {
        Some(i) => s.split_at(i),
        None => (s, "s"),
    };
    let n: u64 = num
        .parse()
        .map_err(|_| anyhow::anyhow!("`{raw}` is not a duration (try 90s, 30m or 1h)"))?;
    Ok(match unit {
        "ms" => Duration::from_millis(n),
        "s" => Duration::from_secs(n),
        "m" => Duration::from_secs(n * 60),
        "h" => Duration::from_secs(n * 3600),
        _ => bail!("`{raw}` is not a duration (try 90s, 30m or 1h)"),
    })
}

/// Where one cut's deploy stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Phase {
    /// No runs yet for the cut's commit.
    Waiting,
    InProgress,
    Success,
    Failure,
    /// Every run there is succeeded, and an expected workflow has none.
    Incomplete,
}

impl Phase {
    pub fn of(status: &Value) -> Phase {
        match status.get("summary").and_then(Value::as_str) {
            Some("success") if missing(status).is_empty() => Phase::Success,
            Some("success" | "incomplete") => Phase::Incomplete,
            Some("failure") => Phase::Failure,
            Some("in_progress") => Phase::InProgress,
            _ => Phase::Waiting,
        }
    }

    pub fn finished(self) -> bool {
        matches!(self, Phase::Success | Phase::Failure)
    }
}

/// The workflows the cut's push is expected to run that have no run yet, as
/// the server names them (`missing`); none from a server that names none.
pub fn missing(status: &Value) -> Vec<String> {
    status
        .get("missing")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|n| n.as_str().map(str::to_owned))
        .collect()
}

/// One run, as `archives.deploy_status` lists it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Run {
    pub id: String,
    pub name: String,
    pub status: String,
    pub conclusion: Option<String>,
    pub url: Option<String>,
}

pub fn runs(status: &Value) -> Vec<Run> {
    let s = |r: &Value, k: &str| r.get(k).and_then(Value::as_str).map(str::to_owned);
    status
        .get("runs")
        .and_then(Value::as_array)
        .map(|rs| {
            rs.iter()
                .map(|r| Run {
                    id: r
                        .get("id")
                        .map(|v| v.as_str().map_or_else(|| v.to_string(), str::to_owned))
                        .unwrap_or_default(),
                    name: s(r, "name").unwrap_or_else(|| "(run)".into()),
                    status: s(r, "status").unwrap_or_else(|| "unknown".into()),
                    conclusion: s(r, "conclusion"),
                    url: s(r, "html_url"),
                })
                .collect()
        })
        .unwrap_or_default()
}

fn job_state(job: Option<&Value>) -> Option<&str> {
    job?.get("state").and_then(Value::as_str)
}

/// Why a push job failed: its `failure`, which a server gives once it has.
pub fn push_failure(job: &Value) -> &str {
    ["failure", "last_error"]
        .iter()
        .find_map(|k| job.get(*k).and_then(Value::as_str))
        .unwrap_or("no reason given")
}

/// Where a push job stands, in words: `job` as archives.push answers it, or
/// `push_job` of archives.deploy_status. `None` once it is done, and where
/// the server names no job.
pub fn push_words(job: Option<&Value>) -> Option<String> {
    job_words("push", job)
}

/// The same of any archive job, `what` naming its work: a push or a render.
pub fn job_words(what: &str, job: Option<&Value>) -> Option<String> {
    let state = job_state(job)?;
    let job = job?;
    Some(match state {
        "queued" => match job.get("queue_position").and_then(Value::as_u64) {
            Some(n) => format!("{what} queued, position {n}"),
            None => format!("{what} queued"),
        },
        "running" => format!("{what} running"),
        "retrying" => format!("{what} retrying after: {}", push_failure(job)),
        "failed" => format!("{what} FAILED: {}", push_failure(job)),
        _ => return None,
    })
}

/// Whether the tree's latest push has yet to reach the remote.
pub fn push_pending(status: &Value) -> bool {
    matches!(
        job_state(status.get("push_job")),
        Some("queued" | "running" | "retrying")
    )
}

/// Whether the tree's latest push failed.
pub fn push_failed(status: &Value) -> bool {
    job_state(status.get("push_job")) == Some("failed")
}

/// The word a run shows: its conclusion once completed, else its status.
pub fn run_state(r: &Run) -> &str {
    match (&r.conclusion, r.status.as_str()) {
        (Some(c), "completed") => c,
        _ => &r.status,
    }
}

fn mark(state: &str) -> &'static str {
    match state {
        "success" => "✓",
        "failure" | "timed_out" | "startup_failure" => "✗",
        "cancelled" | "skipped" | "neutral" | "action_required" => "–",
        _ => "…",
    }
}

/// A reading with the runs that were already there before this push left
/// out, its `summary` recomputed from the runs that remain. A push of a
/// commit the remote already has starts no run of its own; without this, the
/// earlier push's runs would be reported as this push's deploy.
pub fn without_runs(status: &Value, prior: &[String]) -> Value {
    let mut v = status.clone();
    if prior.is_empty() {
        return v;
    }
    let kept: Vec<Value> = status
        .get("runs")
        .and_then(Value::as_array)
        .map(|rs| {
            rs.iter()
                .filter(|r| {
                    let id = r
                        .get("id")
                        .map(|v| v.as_str().map_or_else(|| v.to_string(), str::to_owned))
                        .unwrap_or_default();
                    !prior.contains(&id)
                })
                .cloned()
                .collect()
        })
        .unwrap_or_default();
    let summary = if kept.is_empty() {
        "waiting"
    } else if kept
        .iter()
        .any(|r| r.get("status").and_then(Value::as_str) != Some("completed"))
    {
        "in_progress"
    } else if kept.iter().all(|r| {
        matches!(
            r.get("conclusion").and_then(Value::as_str),
            Some("success" | "skipped" | "neutral")
        )
    }) {
        // What the server says is missing is missing whichever runs are kept.
        if Phase::of(status) == Phase::Incomplete {
            "incomplete"
        } else {
            "success"
        }
    } else {
        "failure"
    };
    v["runs"] = Value::Array(kept);
    v["summary"] = Value::String(summary.into());
    v
}

/// Progress lines for what changed between two readings of the same cut.
pub fn changes(label: &str, before: Option<&Value>, now: &Value) -> Vec<String> {
    let old = before.map(runs).unwrap_or_default();
    let mut out = Vec::new();
    if before.is_none() {
        if let Some(c) = now.get("commit_id").and_then(Value::as_str) {
            out.push(format!(
                "{label}: watching commit {} on {}",
                &c[..c.len().min(12)],
                now.get("remote")
                    .and_then(Value::as_str)
                    .unwrap_or("its remote")
            ));
        }
    }
    let was = before.and_then(|b| push_words(b.get("push_job")));
    let push = push_words(now.get("push_job"));
    if push != was {
        let line = push.unwrap_or_else(|| "push done".into());
        out.push(format!("{label}: {line}"));
    }
    for r in runs(now) {
        let prev = old.iter().find(|o| o.id == r.id);
        if prev.map(run_state) != Some(run_state(&r)) {
            let state = run_state(&r);
            out.push(format!("{label}: {} {} {state}", mark(state), r.name));
        }
    }
    out
}

/// The failed jobs a server names in a failed run: each with its failed
/// steps, its annotations, and a note where the server left something out.
/// Empty for a run that has none, and from a server that names none.
fn failed_jobs(run: &Value) -> String {
    let text = |v: &Value, k: &str| v.get(k).and_then(Value::as_str).map(str::to_owned);
    let list = |v: &Value, k: &str| v.get(k).and_then(Value::as_array).cloned();
    let mut out = String::new();
    for job in list(run, "failed_jobs").unwrap_or_default() {
        let state = text(&job, "conclusion").unwrap_or_else(|| "failure".into());
        let name = text(&job, "name").unwrap_or_else(|| "(job)".into());
        let id = job.get("id").map(Value::to_string).unwrap_or_default();
        out.push_str(&format!("    {} {name} (job {id})  {state}", mark(&state)));
        if let Some(u) = text(&job, "html_url") {
            out.push_str(&format!("  {u}"));
        }
        out.push('\n');
        for step in list(&job, "failed_steps").unwrap_or_default() {
            let number = step.get("number").and_then(Value::as_u64);
            out.push_str(&format!(
                "      step {}: {}\n",
                number.map_or_else(|| "?".into(), |n| n.to_string()),
                text(&step, "name").unwrap_or_default()
            ));
        }
        for note in list(&job, "annotations").unwrap_or_default() {
            let mut line = text(&note, "level").unwrap_or_else(|| "note".into());
            if let Some(path) = text(&note, "path") {
                line.push_str(&format!(" {path}"));
                if let Some(n) = note.get("line").and_then(Value::as_u64) {
                    line.push_str(&format!(":{n}"));
                }
            }
            for part in ["title", "message"] {
                if let Some(said) = text(&note, part) {
                    line.push_str(&format!(": {said}"));
                }
            }
            // Every line of it stays under its job.
            out.push_str(&format!("      {}\n", line.replace('\n', "\n        ")));
        }
        if let Some(note) = text(&job, "note") {
            out.push_str(&format!("      {note}\n"));
        }
    }
    if let Some(note) = text(run, "failed_jobs_note") {
        out.push_str(&format!("    {note}\n"));
    }
    out
}

/// The final table for one cut: one line per run, failures with their URL
/// and the failed jobs the server names.
pub fn render(label: &str, status: &Value) -> String {
    let phase = Phase::of(status);
    let push = push_words(status.get("push_job"));
    let head = match phase {
        Phase::Success => "deployed",
        Phase::Failure => "FAILED",
        Phase::InProgress => "still running",
        Phase::Incomplete => "INCOMPLETE",
        // No run yet: the push has not reached the remote, or started none.
        Phase::Waiting => push.as_deref().unwrap_or("no runs"),
    };
    let cut = status.get("cut").and_then(Value::as_str);
    let what = match status.get("release").and_then(Value::as_u64) {
        Some(n) => format!("release {n}"),
        None => format!("cut {}", cut.unwrap_or("-")),
    };
    let mut out = format!(
        "{label}: {head} ({what}, commit {})\n",
        status
            .get("commit_id")
            .and_then(Value::as_str)
            .map_or("-", |c| &c[..c.len().min(12)])
    );
    let all = runs(status);
    let width = all
        .iter()
        .map(|r| r.name.chars().count())
        .max()
        .unwrap_or(0);
    let given = status.get("runs").and_then(Value::as_array);
    for (r, run) in all.into_iter().zip(given.into_iter().flatten()) {
        let state = run_state(&r);
        out.push_str(&format!("  {} {:<width$}  {state}", mark(state), r.name));
        if state != "success" {
            if let Some(u) = &r.url {
                out.push_str(&format!("  {u}"));
            }
        }
        out.push('\n');
        out.push_str(&failed_jobs(run));
    }
    for name in missing(status) {
        out.push_str(&format!("  … {name}  has not reported\n"));
    }
    out.trim_end().to_string()
}

/// The runs and deploys on record for a cut, as cuts.list answers it: one
/// line each, with its evidence class.
pub fn cut_reports(cut: &Value) -> String {
    let list = |k: &str| {
        cut.get(k)
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default()
    };
    let mut out = format!("cut {}\n", field(cut, "name"));
    for r in list("runs") {
        let state = match field(&r, "conclusion") {
            c if c.is_empty() => field(&r, "status"),
            c => c,
        };
        let name = field(&r, "name");
        out.push_str(&format!("  {} run {name}: {state}", mark(&state)));
        // Who says so: a claim is never shown as the provider's report.
        let class = field(&r, "evidence_class");
        if !class.is_empty() {
            out.push_str(&format!(" ({class})"));
        }
        let url = field(&r, "url");
        if state != "success" && !url.is_empty() {
            out.push_str(&format!("  {url}"));
        }
        out.push('\n');
    }
    for d in list("deploys") {
        let outcome = field(&d, "outcome");
        let sign = match outcome.as_str() {
            "succeeded" => mark("success"),
            "failed" => mark("failure"),
            _ => mark("neutral"),
        };
        out.push_str(&format!(
            "  {sign} deploy {} to {}: {outcome} ({})\n",
            field(&d, "deploy"),
            field(&d, "environment"),
            field(&d, "evidence_class")
        ));
    }
    if out.lines().count() == 1 {
        out.push_str("  no run or deploy on record\n");
    }
    out.trim_end().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn runs_from_before_the_push_are_left_out() {
        let v = serde_json::json!({"summary": "success", "runs": [
            {"id": 1, "name": "Deploy", "status": "completed", "conclusion": "success"},
            {"id": 2, "name": "Deploy", "status": "in_progress"}
        ]});
        let w = without_runs(&v, &["1".to_string()]);
        assert_eq!(w["runs"].as_array().unwrap().len(), 1);
        assert_eq!(Phase::of(&w), Phase::InProgress);
        let none = without_runs(&v, &["1".to_string(), "2".to_string()]);
        assert_eq!(Phase::of(&none), Phase::Waiting);
        assert_eq!(without_runs(&v, &[]), v);
    }
    use serde_json::json;

    #[test]
    fn durations() {
        assert_eq!(parse_duration("90").unwrap(), Duration::from_secs(90));
        assert_eq!(parse_duration("250ms").unwrap(), Duration::from_millis(250));
        assert_eq!(parse_duration("30m").unwrap(), Duration::from_secs(1800));
        assert_eq!(parse_duration("1h").unwrap(), Duration::from_secs(3600));
        assert!(parse_duration("soon").is_err());
        assert!(parse_duration("5d").is_err());
    }

    fn status(summary: &str, runs: Value) -> Value {
        json!({"cut": "c1", "commit_id": "ed62d2450a736ed282b5272af4b90739111b1c97",
               "remote": "https://github.com/o/r.git", "summary": summary, "runs": runs})
    }

    #[test]
    fn a_push_is_named_until_it_is_done() {
        let with = |job: Value| {
            let mut v = status("none", json!([]));
            v["push_job"] = job;
            v
        };
        let queued = with(json!({"state": "queued", "queue_position": 4}));
        let running = with(json!({"state": "running"}));
        let done = with(json!({"state": "done"}));
        let failed = with(json!({"state": "failed", "failure": "refused", "last_error": null}));
        assert!(push_pending(&queued) && push_pending(&running));
        assert!(!push_pending(&done) && !push_pending(&failed));
        assert!(push_failed(&failed) && !push_failed(&done));
        assert_eq!(push_words(None), None);
        assert_eq!(push_words(Some(&Value::Null)), None);
        assert_eq!(
            changes("t", Some(&queued), &running),
            vec!["t: push running"]
        );
        assert_eq!(changes("t", Some(&running), &done), vec!["t: push done"]);
        assert!(render("t", &queued).starts_with("t: push queued, position 4 (cut c1"));
        assert!(render("t", &failed).starts_with("t: push FAILED: refused (cut c1"));
        assert!(render("t", &done).starts_with("t: no runs (cut c1"));
    }

    #[test]
    fn a_failed_run_shows_its_failed_jobs() {
        let v = status(
            "failure",
            json!([{"id": 1, "name": "ci", "status": "completed", "conclusion": "failure",
                    "html_url": "https://x/1", "failed_jobs_note": "Only 10 are answered.",
                    "failed_jobs": [
                {"id": 11, "name": "check", "conclusion": "failure", "html_url": "https://x/11",
                 "failed_steps": [{"number": 2, "name": "Types", "conclusion": "failure"}],
                 "annotations": [
                    {"level": "failure", "path": "src/a.ts", "line": 3, "title": "TS2322",
                     "message": "not assignable\nto string"},
                    {"level": "warning", "path": null, "line": null, "title": null,
                     "message": "old action"}],
                 "note": "Only 10 of its annotations are answered."}]}]),
        );
        let expected = "  ✗ ci  failure  https://x/1
    ✗ check (job 11)  failure  https://x/11
      step 2: Types
      failure src/a.ts:3: TS2322: not assignable
        to string
      warning: old action
      Only 10 of its annotations are answered.
    Only 10 are answered.";
        let shown = render("t", &v);
        assert_eq!(shown.split_once('\n').unwrap().1, expected);
    }

    /// Carbon Forge ADR-0242 D5, Update of 2026-12-23: a workflow that has not
    /// reported is never a success, also when an earlier push's runs are left
    /// out and the summary is worked out here.
    #[test]
    fn a_missing_workflow_is_never_a_success() {
        let mut v = status(
            "incomplete",
            json!([{"id": 1, "name": "ci", "status": "completed", "conclusion": "success"},
                   {"id": 2, "name": "ci", "status": "completed", "conclusion": "success"}]),
        );
        v["missing"] = json!(["deploy"]);
        assert_eq!(Phase::of(&v), Phase::Incomplete);
        assert!(!Phase::of(&v).finished());
        assert_eq!(
            Phase::of(&without_runs(&v, &["1".to_string()])),
            Phase::Incomplete
        );
        let table = render("t", &v);
        assert!(table.starts_with("t: INCOMPLETE (cut c1"), "{table}");
        assert!(table.contains("deploy  has not reported"), "{table}");
        // A server that answers `missing` beside a success it should not have.
        v["summary"] = json!("success");
        assert_eq!(Phase::of(&v), Phase::Incomplete);
    }

    #[test]
    fn phases_and_changes() {
        let a = status(
            "in_progress",
            json!([{"id": 1, "name": "ci", "status": "in_progress"}]),
        );
        let b = status(
            "failure",
            json!([{"id": 1, "name": "ci", "status": "completed", "conclusion": "failure",
                    "html_url": "https://x/1"}]),
        );
        assert_eq!(Phase::of(&a), Phase::InProgress);
        assert_eq!(Phase::of(&b), Phase::Failure);
        assert!(Phase::of(&b).finished());
        assert_eq!(Phase::of(&json!({"summary": "none"})), Phase::Waiting);
        let first = changes("t", None, &a);
        assert!(first[0].contains("watching commit ed62d2450a73"));
        assert!(first[1].contains("ci in_progress"));
        assert!(changes("t", Some(&a), &a).is_empty(), "no change, no line");
        assert_eq!(changes("t", Some(&a), &b), vec!["t: ✗ ci failure"]);
        let table = render("t", &b);
        assert!(table.starts_with("t: FAILED (cut c1, commit ed62d2450a73)"));
        assert!(table.contains("https://x/1"));
    }
}
