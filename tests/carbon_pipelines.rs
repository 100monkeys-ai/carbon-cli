//! This repository's Carbon pipelines (zaru ITEM-213; Carbon SCM chapter 12,
//! Pipelines; Carbon Forge ADR-0216 D2 and ADR-0217 D2.2, D4 and D7).
//!
//! `.carbon/pipelines/ci.yaml` is `.github/workflows/ci.yml` translated onto
//! AEGIS: one inline manifest that Carbon dispatches on every cut's
//! candidate, and on a lane only when asked, with the definition read from
//! the trunk (R12.6).
//! These tests read it as Carbon reads a pipeline file (R12.2): exactly its
//! keys, `name` the file's, `spec` an inline manifest of kind Workflow.
//!
//! Each GitHub job keeps a state of its own name (the job id in capitals,
//! `-` as `_`), and each of `check`'s operating systems is translated or
//! named in [`OS_NOT_TRANSLATED`] with its reason, so a job or an operating
//! system added to ci.yml without its translation fails here. Every other
//! GitHub workflow stays on GitHub with the reason in [`STAYS_ON_GITHUB`].

use std::collections::BTreeSet;
use std::path::Path;

use serde_yaml::{Mapping, Value};

const ROOT: &str = env!("CARGO_MANIFEST_DIR");

/// GitHub workflows that are not translated, each with the reason.
const STAYS_ON_GITHUB: &[(&str, &str)] = &[(
    "release.yml",
    "it builds the binaries on macOS and Windows runners and publishes to crates.io and GitHub \
     Releases; AEGIS has no macOS or Windows runner and no publish binding for this tree, so it \
     stays on GitHub until the cutover",
)];

/// The operating systems of ci.yml's `check` matrix with no full state here.
const OS_NOT_TRANSLATED: &[(&str, &str)] = &[
    (
        "macos-latest",
        "AEGIS runs no macOS step (ADR-0217 D4.3: runs-on macos-* is not translated); \
         the GitHub run on the archive keeps it (ADR-0217 D7.1)",
    ),
    (
        "windows-latest",
        "AEGIS runs no Windows step (ADR-0217 D4.3); CHECK_WINDOWS cross-checks clippy for \
         x86_64-pc-windows-gnu on Linux (carbon-scm ITEM-16), and the tests stay with the \
         GitHub run on the archive",
    ),
];

/// The jobs whose every `run` line the state runs unchanged.
const SAME_COMMANDS: &[&str] = &["check", "package"];

fn read(path: &str) -> String {
    std::fs::read_to_string(Path::new(ROOT).join(path))
        .unwrap_or_else(|e| panic!("{path} is not readable: {e}"))
}

fn yaml(path: &str) -> Mapping {
    match serde_yaml::from_str::<Value>(&read(path)) {
        Ok(Value::Mapping(m)) => m,
        Ok(other) => panic!("{path} is not a mapping: {other:?}"),
        Err(e) => panic!("{path} is not YAML: {e}"),
    }
}

fn key<'a>(m: &'a Mapping, k: &str) -> Option<&'a Value> {
    m.get(Value::String(k.to_string()))
}

fn ci() -> Mapping {
    yaml(".carbon/pipelines/ci.yaml")
}

fn spec() -> Mapping {
    match key(&ci(), "spec") {
        Some(Value::Mapping(m)) => m.clone(),
        other => panic!("ci.yaml's spec is not a manifest: {other:?}"),
    }
}

fn states() -> Mapping {
    spec()["spec"]["states"]
        .as_mapping()
        .expect("ci.yaml's manifest has states")
        .clone()
}

fn github_jobs() -> Mapping {
    key(&yaml(".github/workflows/ci.yml"), "jobs")
        .and_then(Value::as_mapping)
        .expect("ci.yml has jobs")
        .clone()
}

/// The state a GitHub job translates to: its id in capitals, `-` as `_`.
fn state_of_job(job: &str) -> String {
    job.to_uppercase().replace('-', "_")
}

/// A state's command, its lines joined.
fn command_of(state: &str) -> String {
    let states = states();
    let command = states
        .get(Value::String(state.to_string()))
        .unwrap_or_else(|| panic!("ci.yaml has no state {state}"))["command"]
        .as_sequence()
        .unwrap_or_else(|| panic!("{state} has no command"));
    command
        .iter()
        .map(|c| c.as_str().expect("a command string"))
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
fn the_pipelines_are_ci_and_nothing_else() {
    let mut names: Vec<String> = std::fs::read_dir(Path::new(ROOT).join(".carbon/pipelines"))
        .expect(".carbon/pipelines exists")
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    assert_eq!(names, ["ci.yaml"]);
}

#[test]
fn the_envelope_is_what_carbon_reads() {
    let ci = ci();
    let mut keys: Vec<&str> = ci
        .keys()
        .map(|k| k.as_str().expect("a string key"))
        .collect();
    keys.sort();
    assert_eq!(keys, ["concurrency", "name", "on", "spec"]);
    assert_eq!(key(&ci, "name").and_then(Value::as_str), Some("ci"));
    let spec = spec();
    assert_eq!(
        key(&spec, "kind").and_then(Value::as_str),
        Some("Workflow"),
        "spec must be an inline AEGIS manifest of kind Workflow"
    );
    let initial = spec["spec"]["initial_state"]
        .as_str()
        .expect("the manifest names its initial state");
    assert!(
        states().contains_key(Value::String(initial.to_string())),
        "the initial state {initial} is not a state"
    );
}

/// AEGIS starts every state whose needs are met at once, on whichever server
/// asks first, and three of our four have 2 CPUs and 7 GB and also run
/// production. So the states are one row: each waits for the one before it
/// (zaru ITEM-1341, ITEM-1939).
#[test]
fn the_states_run_one_after_another() {
    let states = states();
    let mut at = "START".to_string();
    let mut row = vec![at.clone()];
    loop {
        let next: Vec<String> = states
            .iter()
            .filter(|(_, state)| {
                let needs = state["needs"].as_sequence();
                needs.is_some_and(|n| n.iter().any(|need| need.as_str() == Some(at.as_str())))
            })
            .map(|(name, _)| name.as_str().unwrap_or("?").to_string())
            .collect();
        assert!(next.len() <= 1, "{next:?} start together after {at}");
        let Some(next) = next.into_iter().next() else {
            break;
        };
        assert!(!row.contains(&next), "{next} waits for itself: {row:?}");
        row.push(next.clone());
        at = next;
    }
    assert_eq!(row.len(), states.len(), "states outside the row {row:?}");
}

/// What every step says before its work: the most memory it used, printed at
/// its end; that the tree is there, since on an empty /workspace a step can
/// pass and say nothing; and how many files it sees (zaru ITEM-1341).
const FIRST_LINES: &str = r#"set -eu
trap 'echo "memory-peak $(cat /sys/fs/cgroup/memory.peak || echo unknown)"' EXIT
[ -n "$(ls -A /workspace)" ] || { echo "the tree is not mounted"; exit 1; }
echo "tree-files $(find /workspace ! -type d | wc -l)"
"#;

#[test]
fn every_step_begins_by_saying_what_it_saw() {
    let states = states();
    let mut silent = Vec::new();
    for (name, state) in &states {
        if state["kind"].as_str() != Some("ContainerRun") {
            continue;
        }
        let name = name.as_str().unwrap_or("?");
        if !command_of(name).starts_with(FIRST_LINES) {
            silent.push(name.to_string());
        }
    }
    assert!(
        silent.is_empty(),
        "steps that do not begin with the lines of FIRST_LINES: {silent:?}"
    );
}

/// The runs of one snapshot have a group of their own, so a run that gates a
/// cut is never cancelled by another run of the same revision (zaru
/// ITEM-1072).
#[test]
fn a_cut_has_a_concurrency_group_of_its_own() {
    let ci = ci();
    let group = key(&ci, "concurrency").and_then(|c| c["group"].as_str());
    assert_eq!(
        group,
        Some(
            "ci-{{#if input.carbon_pipeline.lane}}lane-{{input.carbon_pipeline.lane}}{{else}}\
             {{#if input.carbon_pipeline.snapshot_id}}cut-{{input.carbon_pipeline.snapshot_id}}\
             {{else}}rev-{{input.carbon_pipeline.revision_id}}{{/if}}{{/if}}"
        )
    );
}

/// A cut's candidate runs ci, with no filter, so what is cut has been
/// tested. A lane's patch, a landing and the cut itself start no run: a lane
/// is run when asked (zaru ITEM-1341).
#[test]
fn only_a_cuts_candidate_starts_a_run_by_itself() {
    let on = key(&ci(), "on")
        .and_then(Value::as_mapping)
        .expect("ci.yaml's on is a mapping")
        .clone();
    let mut events: Vec<&str> = on.keys().map(|k| k.as_str().unwrap()).collect();
    events.sort();
    assert_eq!(events, ["cut.prepared", "manual"]);
    for (event, filters) in &on {
        let filters = filters.as_mapping().cloned().unwrap_or_default();
        assert!(
            filters.is_empty(),
            "{} filters {filters:?}: every candidate runs ci",
            event.as_str().unwrap()
        );
    }
}

#[test]
fn every_github_job_has_its_state() {
    let states = states();
    let missing: Vec<String> = github_jobs()
        .keys()
        .map(|k| state_of_job(k.as_str().unwrap()))
        .filter(|s| !states.contains_key(Value::String(s.clone())))
        .collect();
    assert!(missing.is_empty(), "ci.yml jobs with no state: {missing:?}");
}

#[test]
fn every_os_of_check_is_translated_or_has_a_reason() {
    let jobs = github_jobs();
    let os: BTreeSet<String> = jobs[&Value::String("check".into())]["strategy"]["matrix"]["os"]
        .as_sequence()
        .expect("check runs over a matrix of os")
        .iter()
        .map(|v| v.as_str().unwrap().to_string())
        .collect();
    let mut expected: BTreeSet<String> = OS_NOT_TRANSLATED
        .iter()
        .map(|(o, _)| o.to_string())
        .collect();
    expected.insert("ubuntu-latest".to_string());
    assert_eq!(
        os, expected,
        "check's operating systems are ubuntu-latest, translated as CHECK, and OS_NOT_TRANSLATED"
    );
    assert!(
        states().contains_key(Value::String("CHECK_WINDOWS".into())),
        "windows-latest's clippy cross-check is CHECK_WINDOWS"
    );
}

#[test]
fn every_github_workflow_is_translated_or_stays_with_a_reason() {
    let mut files: Vec<String> = std::fs::read_dir(Path::new(ROOT).join(".github/workflows"))
        .expect(".github/workflows exists")
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    files.sort();
    let mut expected: Vec<String> = STAYS_ON_GITHUB.iter().map(|(f, _)| f.to_string()).collect();
    expected.push("ci.yml".to_string());
    expected.sort();
    assert_eq!(
        files, expected,
        "ci.yml is translated; every other workflow is in STAYS_ON_GITHUB"
    );
}

/// One run names every fault: a check that fails stops none after it, a test
/// file that fails stops none after it (`--no-fail-fast`), and any makes the
/// step red at its end. The step says which: each check's name is printed
/// before it begins, and the line before the step's end names the checks that
/// failed, each with its exit code, or none. A check can fail without a word
/// a reader searches for, as `cargo fmt --check` does. The output has no
/// colour codes.
#[test]
fn check_runs_clippy_and_the_tests_after_a_format_fault() {
    let command = command_of("CHECK");
    let lines: Vec<&str> = command.lines().map(str::trim).collect();
    let from = lines
        .iter()
        .position(|l| *l == "status=0")
        .expect("status starts at 0");
    assert_eq!(
        lines[from..],
        [
            "status=0",
            "failed=\"\"",
            "echo \"check-begins fmt\"",
            "cargo fmt --all --check || { failed=\"$failed fmt:$?\"; status=1; }",
            "echo \"check-begins clippy\"",
            "cargo clippy --all-targets --locked -- -D warnings || { failed=\"$failed clippy:$?\"; status=1; }",
            "echo \"check-begins test\"",
            "cargo test --locked --no-fail-fast || { failed=\"$failed test:$?\"; status=1; }",
            "echo \"check-failed:${failed:- none}\"",
            "exit \"$status\"",
        ]
    );
    let check = &states()[&Value::String("CHECK".into())];
    assert_eq!(check["env"]["CARGO_TERM_COLOR"].as_str(), Some("never"));
}

/// GitHub's commands run unchanged: every `run` line of the job is a line of
/// its state's command, which may go on after it failed: what follows ` || `
/// on the line notes the failure. A step that runs only once the job is red
/// reports and checks nothing, and what keeps a command's output for it is no
/// part of the command.
#[test]
fn the_states_run_the_github_commands() {
    let jobs = github_jobs();
    for job in SAME_COMMANDS {
        let command = command_of(&state_of_job(job));
        let lines: BTreeSet<&str> = command
            .lines()
            .map(|l| l.trim().split(" || ").next().unwrap_or_default())
            .collect();
        let steps = jobs[&Value::String(job.to_string())]["steps"]
            .as_sequence()
            .unwrap_or_else(|| panic!("{job} has steps"));
        for step in steps {
            let Some(run) = step["run"].as_str() else {
                continue;
            };
            if step["if"].as_str() == Some("failure()") {
                continue;
            }
            // `set -…` is the shell's setup, which each state makes for itself.
            for line in run
                .lines()
                .map(str::trim)
                .filter(|l| !l.is_empty() && !l.starts_with("set -"))
                .map(|l| l.split(" 2>&1 | tee ").next().unwrap_or_default())
            {
                assert!(
                    lines.contains(line),
                    "{job}'s `{line}` is not in {}'s command",
                    state_of_job(job)
                );
            }
        }
    }
    // cargo test runs with no keychain, as on GitHub.
    let check = &states()[&Value::String("CHECK".into())];
    assert_eq!(check["env"]["CARBON_KEYRING"].as_str(), Some("off"));
}

/// The trailer check verifies the run's tree against a manifest digest; with
/// none to compare, `carbon seal verify` compares nothing and passes, so the
/// state must never run it without `--manifest` (zaru ITEM-809).
#[test]
fn the_phenotype_check_compares_a_manifest() {
    let command = command_of("VERIFY_PHENOTYPE");
    let verify: Vec<&str> = command
        .lines()
        .map(str::trim)
        .filter(|l| l.contains("seal verify"))
        .collect();
    assert!(
        !verify.is_empty(),
        "VERIFY_PHENOTYPE runs carbon seal verify"
    );
    for line in verify {
        assert!(line.contains("--manifest"), "`{line}` compares nothing");
    }
}

/// AEGIS renders a value the run lacks as an error text, never as nothing
/// (its templates are strict). A run may name no manifest digest, so the
/// digest is read under a guard: VERIFY_PHENOTYPE then finds it empty and
/// says why it fails, instead of comparing the tree with an error text (zaru
/// ITEM-1683).
#[test]
fn a_run_with_no_manifest_digest_leaves_it_empty() {
    let states = states();
    let manifest = states[&Value::String("VERIFY_PHENOTYPE".into())]["env"]["CARBON_MANIFEST"]
        .as_str()
        .expect("VERIFY_PHENOTYPE names CARBON_MANIFEST");
    assert_eq!(
        manifest,
        "{{#if input.carbon_pipeline.manifest_sha256}}\
         {{input.carbon_pipeline.manifest_sha256}}{{/if}}"
    );
}

/// The Debian images' apt reads deb.debian.org over http, on port 80, and the
/// `apt-debian` preset admits deb.debian.org on 443 alone, as TLS (AEGIS
/// ADR-169 D5): a state that runs apt-get on such an image points apt at
/// https first, or the network layer refuses every fetch and the state
/// fails (zaru ITEM-1343).
const APT_OVER_HTTPS: &str = "sed -i 's|http://deb.debian.org|https://deb.debian.org|g' /etc/apt/sources.list.d/debian.sources";

#[test]
fn apt_fetches_over_https_as_the_apt_debian_preset_admits() {
    let states = states();
    let mut refused = Vec::new();
    for (name, state) in &states {
        let name = name.as_str().unwrap_or("?");
        let command: Vec<&str> = state["command"]
            .as_sequence()
            .map(|c| c.iter().filter_map(Value::as_str).collect())
            .unwrap_or_default();
        let command = command.join("\n");
        let Some(apt) = command.find("apt-get") else {
            continue;
        };
        match command.find(APT_OVER_HTTPS) {
            Some(https) if https < apt => {}
            _ => refused.push(name.to_string()),
        }
    }
    assert!(
        refused.is_empty(),
        "states that run apt-get before `{APT_OVER_HTTPS}`: {refused:?}"
    );
}

/// Every image a state or service pulls is pinned by digest from our mirror.
#[test]
fn every_image_is_pinned_from_our_mirror() {
    fn walk(v: &Value, at: &str, out: &mut Vec<String>) {
        match v {
            Value::Mapping(m) => {
                for (k, v) in m {
                    let k = k.as_str().unwrap_or("?");
                    if k == "image" {
                        if let Some(image) = v.as_str() {
                            if !(image.starts_with("ghcr.io/100monkeys-ai/mirror/")
                                && image.contains("@sha256:"))
                            {
                                out.push(format!("{at}.{k}: {image}"));
                            }
                        }
                    }
                    walk(v, &format!("{at}.{k}"), out);
                }
            }
            Value::Sequence(s) => {
                for (i, v) in s.iter().enumerate() {
                    walk(v, &format!("{at}[{i}]"), out);
                }
            }
            _ => {}
        }
    }
    let mut refused = Vec::new();
    walk(&Value::Mapping(spec()), "spec", &mut refused);
    assert!(
        refused.is_empty(),
        "images not pinned by digest from ghcr.io/100monkeys-ai/mirror/: {refused:?}"
    );
}
