//! How the release workflow publishes the crate.
//!
//! `.github/workflows/release.yml` builds the crate as crates.io receives it
//! in the `package` job, which is given no secret. The `crates` job then
//! uploads it with `cargo publish --no-verify`: it builds nothing, restores
//! no cache, and gives the registry token to that one step. The jobs that
//! build, and the one that uploads, check out without keeping credentials.

use std::path::Path;

use serde_yaml::Value;

const ROOT: &str = env!("CARGO_MANIFEST_DIR");
const TOKEN: &str = "secrets.CRATES_TOKEN";

fn job(id: &str) -> Value {
    let path = Path::new(ROOT).join(".github/workflows/release.yml");
    let text = std::fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("release.yml is not readable: {e}"));
    let wf: Value =
        serde_yaml::from_str(&text).unwrap_or_else(|e| panic!("release.yml is not YAML: {e}"));
    let job = wf["jobs"][id].clone();
    assert!(job.is_mapping(), "release.yml has no job {id}");
    job
}

fn steps(job: &Value) -> Vec<Value> {
    job["steps"].as_sequence().cloned().unwrap_or_default()
}

fn text(step: &Value, key: &str) -> String {
    step[key].as_str().unwrap_or_default().to_string()
}

/// Whether any string under `v` contains `needle`.
fn mentions(v: &Value, needle: &str) -> bool {
    match v {
        Value::String(s) => s.contains(needle),
        Value::Mapping(m) => m.values().any(|v| mentions(v, needle)),
        Value::Sequence(s) => s.iter().any(|v| mentions(v, needle)),
        _ => false,
    }
}

#[test]
fn the_crate_is_uploaded_by_one_step_that_builds_nothing() {
    let crates = job("crates");
    assert!(
        !mentions(&crates["env"], "secrets."),
        "the crates job's environment names no secret"
    );
    let mut holders = Vec::new();
    for step in steps(&crates) {
        let uses = text(&step, "uses");
        assert!(
            !uses.contains("rust-cache") && !uses.starts_with("actions/cache"),
            "the crates job restores no cache ({uses})"
        );
        let run = text(&step, "run");
        if mentions(&step, TOKEN) {
            assert!(
                mentions(&step["env"], TOKEN),
                "the token is in the step's environment"
            );
            holders.push(run.trim().to_string());
            continue;
        }
        for line in run.lines().map(str::trim) {
            assert!(
                !line.starts_with("cargo ") && !line.starts_with("cross "),
                "the crates job builds nothing: `{line}`"
            );
        }
    }
    assert_eq!(holders, ["cargo publish --locked --no-verify"]);
}

#[test]
fn the_packaged_crate_is_built_in_its_own_job_before_the_upload() {
    let package = job("package");
    assert!(
        !mentions(&package, "secrets."),
        "the package job is given no secret"
    );
    let builds = steps(&package).iter().any(|step| {
        text(step, "run")
            .lines()
            .any(|line| line.trim() == "cargo package --locked")
    });
    assert!(builds, "the package job runs `cargo package --locked`");
    let needs: Vec<String> = job("crates")["needs"]
        .as_sequence()
        .cloned()
        .unwrap_or_default()
        .iter()
        .filter_map(|n| n.as_str().map(str::to_owned))
        .collect();
    assert!(
        needs.iter().any(|n| n == "package"),
        "the crates job needs package: {needs:?}"
    );
}

#[test]
fn the_jobs_that_build_or_upload_keep_no_checkout_credentials() {
    for id in ["build", "package", "crates"] {
        let checkouts: Vec<Value> = steps(&job(id))
            .into_iter()
            .filter(|step| text(step, "uses").starts_with("actions/checkout@"))
            .collect();
        assert!(!checkouts.is_empty(), "{id} checks out");
        for step in checkouts {
            assert_eq!(
                step["with"]["persist-credentials"].as_bool(),
                Some(false),
                "{id}: its checkout keeps no credentials"
            );
        }
    }
}
