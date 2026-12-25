//! GitHub's Linux runs print how much memory cargo's largest process took
//! (GNU time's "Maximum resident set size"), the figure the sizes in
//! `.carbon/pipelines/ci.yaml` are set from. The command wraps the shell and
//! not the `run` lines, which the Carbon states repeat word for word
//! (`tests/carbon_pipelines.rs`).

use serde_yaml::Value;

const MEASURED: &str = "/usr/bin/time -v bash -e {0}";

fn jobs() -> Value {
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/.github/workflows/ci.yml");
    let text = std::fs::read_to_string(path).expect("ci.yml is readable");
    let ci: Value = serde_yaml::from_str(&text).expect("ci.yml is YAML");
    ci["jobs"].clone()
}

#[test]
fn check_is_measured_on_ubuntu_alone() {
    let shell = jobs()["check"]["defaults"]["run"]["shell"]
        .as_str()
        .expect("check names its shell")
        .to_string();
    assert!(
        shell.contains(&format!("matrix.os == 'ubuntu-latest' && '{MEASURED}'")),
        "check's shell on Ubuntu: {shell}"
    );
}

#[test]
fn every_cargo_step_of_the_other_jobs_is_measured() {
    let jobs = jobs();
    let mut measured = 0;
    for job in ["verify-phenotype", "package"] {
        for step in jobs[job]["steps"].as_sequence().expect("the job has steps") {
            let run = step["run"].as_str().unwrap_or_default();
            if run.contains("cargo ") {
                assert_eq!(step["shell"].as_str(), Some(MEASURED), "{job}: {run}");
                measured += 1;
            }
        }
    }
    assert_eq!(measured, 2);
}
