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

fn states() -> Mapping {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join(".carbon/pipelines/ci.yaml");
    let text = std::fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("{} is not readable: {e}", path.display()));
    let ci: Value = serde_yaml::from_str(&text).expect("ci.yaml is YAML");
    ci["spec"]["spec"]["states"]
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
