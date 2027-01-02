//! A red run of GitHub's ci says at its end which tests failed and why: a
//! reader of a long log gets only its last part, and with `--no-fail-fast`
//! the failures stand in the middle.

use serde_yaml::Value;

/// The steps of ci.yml's `check`, which runs on every system.
fn steps() -> Vec<Value> {
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/.github/workflows/ci.yml");
    let text = std::fs::read_to_string(path).expect("ci.yml is readable");
    let ci: Value = serde_yaml::from_str(&text).expect("ci.yml is YAML");
    ci["jobs"]["check"]["steps"]
        .as_sequence()
        .expect("check has steps")
        .clone()
}

fn run_of(step: &Value) -> &str {
    step["run"].as_str().unwrap_or_default()
}

/// The tests' output is kept in a file, a failure still fails the step, and
/// the last step reads that file when the job is red.
#[test]
fn the_last_step_of_a_red_check_reads_the_tests_output() {
    let steps = steps();
    let tests = steps
        .iter()
        .map(run_of)
        .find(|run| run.contains("cargo test"))
        .expect("check runs the tests");
    assert!(tests.contains("set -o pipefail"), "{tests}");
    assert!(tests.contains("| tee \"$RUNNER_TEMP/tests.log\""));
    let last = steps.last().expect("check has a last step");
    assert_eq!(last["if"].as_str(), Some("failure()"));
    assert_eq!(last["shell"].as_str(), Some("bash"));
    assert!(run_of(last).contains("$RUNNER_TEMP/tests.log"));
}

/// What the last step prints when the tests printed `log`, or left none.
#[cfg(unix)]
fn said_of(log: Option<&str>) -> String {
    let temp = tempfile::tempdir().unwrap();
    if let Some(log) = log {
        std::fs::write(temp.path().join("tests.log"), log).unwrap();
    }
    let steps = steps();
    let out = std::process::Command::new("bash")
        .args(["-eo", "pipefail", "-c", run_of(steps.last().unwrap())])
        .env("RUNNER_TEMP", temp.path())
        .env("LC_ALL", "C")
        .output()
        .unwrap();
    let errors = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{errors}");
    String::from_utf8(out.stdout).unwrap()
}

#[cfg(unix)]
#[test]
fn each_failed_test_is_named_with_its_message_and_as_an_annotation() {
    let log = "\
running 3 tests
test good ... ok
test one::bad ... \u{1b}[31mFAILED\u{1b}[m
test worse ... FAILED

failures:

---- one::bad stdout ----

assertion failed
50% of it

---- worse stdout ----
no luck


failures:
    one::bad
    worse

test result: FAILED. 1 passed; 2 failed

error: test failed, to rerun pass `--test cli`
     Running tests/docs.rs
test fine ... ok
";
    let said = said_of(Some(log));
    let (notes, text) = said.split_once("What failed:\n").expect(&said);
    let notes: Vec<&str> = notes.lines().filter(|l| !l.is_empty()).collect();
    assert_eq!(
        notes,
        [
            "::error::one::bad%0A%0Aassertion failed%0A50%25 of it%0A%0A",
            "::error::worse%0Ano luck%0A%0A%0A",
        ]
    );
    for line in ["one::bad", "50% of it", "worse", "no luck"] {
        assert!(text.lines().any(|l| l == line), "{line}: {text}");
    }
    assert!(text.ends_with("error: test failed, to rerun pass `--test cli`\n"));
    assert!(!said.contains("fine"), "{said}");
}

/// A check that failed before the tests ran has no test to name.
#[cfg(unix)]
#[test]
fn a_check_that_failed_before_the_tests_names_none() {
    assert_eq!(said_of(None), "");
}
