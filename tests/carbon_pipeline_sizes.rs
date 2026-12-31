//! What the ci pipeline asks of the server it lands on (zaru ITEM-1939).
//!
//! AEGIS gives a step to whichever server's worker asks first. Three of our
//! four servers have 2 CPUs and 7 GB and also run production, so the steps
//! that can run at one time must together fit beside it.

use std::collections::BTreeSet;
use std::path::Path;

use serde_yaml::{Mapping, Value};

/// The most the steps that can run at one time may ask for together.
const MOST_MEMORY_MIB: u64 = 3072;
const MOST_CPU_MILLICORES: u64 = 2000;

/// The pipeline's own manifest: its states and its limit.
fn workflow() -> Value {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join(".carbon/pipelines/ci.yaml");
    let text = std::fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("{} is not readable: {e}", path.display()));
    let ci: Value = serde_yaml::from_str(&text).expect("ci.yaml is YAML");
    ci["spec"]["spec"].clone()
}

fn states() -> Mapping {
    workflow()["states"]
        .as_mapping()
        .expect("ci.yaml's manifest has states")
        .clone()
}

fn mebibytes(memory: &str) -> u64 {
    let (number, times) = match (memory.strip_suffix("Gi"), memory.strip_suffix("Mi")) {
        (Some(n), _) => (n, 1024),
        (_, Some(n)) => (n, 1),
        _ => panic!("memory '{memory}' is not a number of Mi or Gi"),
    };
    number.parse::<u64>().expect("a whole number") * times
}

/// The states `name` waits for, directly or through others.
fn waits_for(states: &Mapping, name: &str) -> BTreeSet<String> {
    let mut found = BTreeSet::new();
    let mut pending = vec![name.to_string()];
    while let Some(next) = pending.pop() {
        let needs = states[&Value::String(next)]["needs"]
            .as_sequence()
            .cloned()
            .unwrap_or_default();
        for need in needs {
            let need = need.as_str().expect("a state's name").to_string();
            if found.insert(need.clone()) {
                pending.push(need);
            }
        }
    }
    found
}

/// Every set of steps that can run at one time: none waits for another.
fn together(states: &Mapping) -> Vec<Vec<String>> {
    let mut sets: Vec<Vec<String>> = vec![Vec::new()];
    for (name, state) in states {
        if state["kind"].as_str() != Some("ContainerRun") {
            continue;
        }
        let name = name.as_str().expect("a state's name").to_string();
        let before = waits_for(states, &name);
        let joined: Vec<Vec<String>> = sets
            .iter()
            .filter(|set| {
                set.iter().all(|other| {
                    !before.contains(other) && !waits_for(states, other).contains(&name)
                })
            })
            .map(|set| set.iter().cloned().chain([name.clone()]).collect())
            .collect();
        sets.extend(joined);
    }
    sets
}

/// The hours a step waits for room count against the run, and a run that names
/// no limit has six (AEGIS ADR-015, Update of 2026-12-23).
#[test]
fn a_run_may_wait_for_room_for_hours() {
    assert_eq!(workflow()["timeout"].as_str(), Some("12h"));
}

/// The first lines of every step: the most memory it used, printed at its
/// end; the tree, or it fails, since an empty one could pass and say nothing;
/// and the number of files it sees (zaru ITEM-1341).
#[test]
fn every_step_begins_by_saying_what_it_saw() {
    let first = [
        "set -eu",
        "trap 'echo \"memory-peak $(cat /sys/fs/cgroup/memory.peak || echo unknown)\"' EXIT",
        "[ -n \"$(ls -A /workspace)\" ] || { echo \"the tree is not mounted\"; exit 1; }",
        "echo \"tree-files $(find /workspace ! -type d | wc -l)\"",
    ]
    .join("\n");
    let mut silent = Vec::new();
    for (name, state) in &states() {
        if state["kind"].as_str() != Some("ContainerRun") {
            continue;
        }
        let script = state["command"][0].as_str().unwrap_or_default();
        if !script.starts_with(&first) {
            silent.push(name.as_str().unwrap().to_string());
        }
    }
    assert!(silent.is_empty(), "{silent:?} do not");
}

#[test]
fn the_steps_that_run_together_fit_beside_production_on_a_small_server() {
    let states = states();
    for set in together(&states) {
        let mut memory = 0;
        let mut cpu = 0;
        for name in &set {
            let resources = &states[&Value::String(name.clone())]["resources"];
            memory += mebibytes(
                resources["memory"]
                    .as_str()
                    .expect("a step names its memory"),
            );
            cpu += resources["cpu"].as_u64().expect("a step names its CPU");
        }
        assert!(
            memory <= MOST_MEMORY_MIB && cpu <= MOST_CPU_MILLICORES,
            "{} ask for {memory} MiB and {cpu} millicores together",
            set.join(", ")
        );
    }
}
