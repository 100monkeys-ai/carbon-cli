//! carbon-scm ITEM-27, ADR-0009 Update of 2026-12-21 (U1): `carbon` holds
//! only commands over the SCM tools of the specification's 8.2. No command,
//! argument or help text names a tool that `api/catalog.json`, the catalog
//! generated from the specification, does not hold. A vendor's own tools are
//! reached with `carbon call` or through an extension (ADR-0009 D5, D6), such
//! as Carbon Forge's `carbon-forge`.

use std::collections::BTreeSet;

use clap::CommandFactory as _;

/// The last part of a dotted word that names a file or a host, not a tool
/// (`config.toml`, `carbonforge.dev`, `e.g`).
const NOT_TOOLS: &[&str] = &["json", "toml", "md", "com", "dev", "sock", "g"];

/// The words of `text` shaped as a tool name, `<namespace>.<name>`: one dot
/// between two lowercase words, with no dash, slash or second dot around
/// it, so file names, hosts, versions and rule numbers are not tools.
fn tools_named(text: &str) -> Vec<String> {
    let word = |c: char| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-');
    text.split(|c: char| !word(c))
        .map(|w| w.trim_end_matches('.'))
        .filter(|w| {
            let Some((ns, name)) = w.split_once('.') else {
                return false;
            };
            let part = |p: &str| {
                p.starts_with(|c: char| c.is_ascii_lowercase())
                    && p.chars()
                        .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
            };
            part(ns) && part(name) && !NOT_TOOLS.contains(&name)
        })
        .map(str::to_owned)
        .collect()
}

/// Every text a command shows, by command: its name, its about and long
/// about, and each argument's help, long help and possible values.
fn texts(cmd: &clap::Command, path: &str, out: &mut Vec<(String, String)>) {
    let here = format!("{path} {}", cmd.get_name()).trim().to_owned();
    let mut shown = vec![cmd.get_name().to_owned()];
    for t in [
        cmd.get_about(),
        cmd.get_long_about(),
        cmd.get_before_help(),
        cmd.get_before_long_help(),
        cmd.get_after_help(),
        cmd.get_after_long_help(),
    ]
    .into_iter()
    .flatten()
    {
        shown.push(t.to_string());
    }
    for a in cmd.get_arguments() {
        for t in [a.get_help(), a.get_long_help()].into_iter().flatten() {
            shown.push(t.to_string());
        }
        for v in a.get_possible_values() {
            shown.push(v.get_name().to_owned());
            if let Some(h) = v.get_help() {
                shown.push(h.to_string());
            }
        }
    }
    out.extend(shown.into_iter().map(|t| (here.clone(), t)));
    for sub in cmd.get_subcommands() {
        texts(sub, &here, out);
    }
}

#[test]
fn no_command_or_help_text_names_a_tool_outside_the_specification() {
    let catalog: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/api/catalog.json")).unwrap(),
    )
    .unwrap();
    let scm: BTreeSet<&str> = catalog["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap())
        .collect();
    let mut shown = Vec::new();
    texts(&carbon_cli::cli::Cli::command(), "", &mut shown);
    let mut outside: Vec<String> = shown
        .iter()
        .flat_map(|(cmd, text)| {
            tools_named(text)
                .into_iter()
                .filter(|t| !scm.contains(t.as_str()))
                .map(move |t| format!("`{cmd}` names {t}"))
        })
        .collect();
    outside.dedup();
    assert!(
        outside.is_empty(),
        "carbon holds only commands over the specification's SCM tools (ADR-0009, Update of 2026-12-21); a vendor's tools belong in its extension: {}",
        outside.join("; ")
    );
}

#[test]
fn a_tool_name_is_told_from_a_file_a_host_and_a_version() {
    assert_eq!(
        tools_named("Read it (trees.get), then cortex.ground. Or ledgers.import."),
        ["trees.get", "cortex.ground", "ledgers.import"]
    );
    assert!(
        tools_named(
            "config.toml, cli-surface.json, carbonforge.dev, acme.carbonforge.dev, \
             _meta[\"carbon-scm.com/api\"], e.g. this, 4.0.0, R8.15b, .carbon/materialized.json, tools/list"
        )
        .is_empty()
    );
}
