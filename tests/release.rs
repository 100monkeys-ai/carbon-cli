//! A release of `carbon` carries the extensions it names, built beside it
//! (carbon-scm ADR-0009, Update of 2026-12-22, U6; carbon-scm ITEM-45).
//!
//! `release/extensions.json` names each extension a release carries: the
//! program `carbon-<name>`, built from `repository` at `tag`, whose
//! `Cargo.toml` says `version`. `.github/workflows/release.yml` builds each
//! one for every target with `CARBON_MCP_API_VERSION` set to the API version
//! this carbon speaks, packages it beside `carbon` in every archive, and
//! names it in the release's notes. A release naming none ships `carbon`
//! alone. The code of an extension never enters this tree (U3, U6).

use std::collections::BTreeSet;
use std::path::Path;

use clap::CommandFactory as _;
use serde_yaml::Value;

const ROOT: &str = env!("CARGO_MANIFEST_DIR");

fn read(path: &str) -> String {
    std::fs::read_to_string(Path::new(ROOT).join(path))
        .unwrap_or_else(|e| panic!("{path} is not readable: {e}"))
}

fn extensions() -> serde_json::Value {
    serde_json::from_str(&read("release/extensions.json"))
        .unwrap_or_else(|e| panic!("release/extensions.json is not JSON: {e}"))
}

fn is_version(v: &str) -> bool {
    let parts: Vec<&str> = v.split('.').collect();
    parts.len() == 3
        && parts
            .iter()
            .all(|p| !p.is_empty() && p.chars().all(|c| c.is_ascii_digit()))
}

/// Every `run` script of a job of the release workflow, joined.
fn runs_of(job: &str) -> String {
    let wf: Value = serde_yaml::from_str(&read(".github/workflows/release.yml"))
        .unwrap_or_else(|e| panic!("release.yml is not YAML: {e}"));
    wf["jobs"][job]["steps"]
        .as_sequence()
        .unwrap_or_else(|| panic!("release.yml has no job {job} with steps"))
        .iter()
        .filter_map(|s| s["run"].as_str().map(str::to_owned))
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
fn the_release_names_its_extensions_in_one_file() {
    let x = extensions();
    assert_eq!(
        x["format"].as_str(),
        Some("carbon-release-extensions/1"),
        "release/extensions.json names its format"
    );
    let list = x["extensions"]
        .as_array()
        .expect("release/extensions.json has an extensions array");
    let builtin: BTreeSet<String> = carbon_cli::cli::Cli::command()
        .get_subcommands()
        .map(|c| c.get_name().to_owned())
        .collect();
    let mut names = BTreeSet::new();
    for e in list {
        let mut keys: Vec<&str> = e
            .as_object()
            .expect("each extension is an object")
            .keys()
            .map(String::as_str)
            .collect();
        keys.sort();
        assert_eq!(keys, ["name", "repository", "tag", "version"], "{e}");
        let name = e["name"].as_str().expect("a name");
        assert!(
            name.starts_with(|c: char| c.is_ascii_lowercase())
                && name
                    .chars()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-'),
            "{name}: an extension's name is lowercase letters, digits and -"
        );
        assert!(
            !builtin.contains(name),
            "{name} is a built-in command, which always wins: carbon-{name} would never run"
        );
        assert!(names.insert(name.to_owned()), "{name} is named twice");
        let repo = e["repository"].as_str().expect("a repository");
        assert!(
            repo.starts_with("https://github.com/") && !repo.ends_with('/'),
            "{name}: its repository is the open code it is built from, on GitHub: {repo}"
        );
        assert!(
            !e["tag"].as_str().expect("a tag").is_empty(),
            "{name}: the tag it is built at"
        );
        let version = e["version"].as_str().expect("a version");
        assert!(is_version(version), "{name}: {version} is not X.Y.Z");
    }
}

/// carbon-scm ITEM-45: carbon is built with the list, so `carbon upgrade`
/// knows which extensions its release carries; crates.io builds it from the
/// package, which must hold the file.
#[test]
fn the_crate_holds_the_list_of_extensions() {
    let include = read("Cargo.toml")
        .lines()
        .find(|l| l.starts_with("include = "))
        .expect("Cargo.toml names what the crate holds")
        .to_owned();
    assert!(
        include.contains("\"/release/extensions.json\""),
        "{include}"
    );
}

#[test]
fn every_target_builds_every_extension_for_this_carbons_api() {
    let build = runs_of("build");
    for needed in [
        "release/extensions.json",
        "CARBON_MCP_API_VERSION",
        "api/catalog.json",
        "Cargo.toml",
        "git clone",
    ] {
        assert!(
            build.contains(needed),
            "the build job builds each extension named (it does not mention {needed})"
        );
    }
}

#[test]
fn every_archive_carries_what_its_target_built() {
    let universal = runs_of("universal");
    assert!(
        universal.contains("for "),
        "the universal job joins every program the build made, not carbon alone"
    );
    let publish = runs_of("publish");
    assert!(
        publish.contains("artifacts/bin-$t/\"*") || publish.contains("artifacts/bin-$t/*"),
        "every archive takes every program its target built"
    );
}

#[test]
fn the_notes_name_every_extension_and_its_version() {
    let publish = runs_of("publish");
    assert!(
        publish.contains("release/extensions.json") && publish.contains(".version"),
        "the release's notes name each extension it carries and its version"
    );
    assert!(
        publish.contains("carries no extension"),
        "a release naming none says it ships carbon alone"
    );
}
