//! The published documents this crate carries stay true to the binary:
//! `docs/reference.md` is what `carbon reference` prints, and
//! `api/catalog.json` is a canonical Carbon MCP API catalog for this
//! carbon's version (ADR-0004 D6).

use std::path::Path;
use std::process::Command;

fn root() -> &'static Path {
    Path::new(env!("CARGO_MANIFEST_DIR"))
}

/// Where a generated file and what the parser says now differ: the lines
/// between the first and the last difference, on each side with their numbers,
/// at most `SHOWN` of each.
fn differing_lines(file: &str, now: &str) -> String {
    const SHOWN: usize = 40;
    let file: Vec<&str> = file.split_inclusive('\n').collect();
    let now: Vec<&str> = now.split_inclusive('\n').collect();
    let start = file.iter().zip(&now).take_while(|(a, b)| a == b).count();
    let end = file[start..]
        .iter()
        .rev()
        .zip(now[start..].iter().rev())
        .take_while(|(a, b)| a == b)
        .count();
    let mut out = String::new();
    for (name, lines) in [("file", &file), ("parser", &now)] {
        let differ = &lines[start..lines.len() - end];
        let (from, count) = (start + 1, differ.len());
        out.push_str(&format!("the {name}, {count} line(s) from line {from}:\n"));
        for (i, line) in differ.iter().take(SHOWN).enumerate() {
            let text = match line.strip_suffix('\n') {
                Some(text) => text.to_string(),
                None => format!("{line} (no line break after it)"),
            };
            out.push_str(&format!("  {}: {text}\n", from + i));
        }
        if count > SHOWN {
            out.push_str(&format!("  and {} more\n", count - SHOWN));
        }
    }
    out
}

/// A stale file is mended by reading the failure alone: it names the lines
/// that differ, in the file and as the parser says them.
#[test]
fn a_stale_file_is_told_by_the_lines_that_differ() {
    assert_eq!(
        differing_lines("a\nb\nd\n", "a\nc\ne\nd\n"),
        "the file, 1 line(s) from line 2:\n  2: b\nthe parser, 2 line(s) from line 2:\n  2: c\n  3: e\n"
    );
    // A line that is missing on one side moves none of the others.
    assert_eq!(
        differing_lines("a\nd\n", "a\nb\nd\n"),
        "the file, 0 line(s) from line 2:\nthe parser, 1 line(s) from line 2:\n  2: b\n"
    );
    // A missing line break at the end is a difference that shows.
    assert_eq!(
        differing_lines("a", "a\n"),
        "the file, 1 line(s) from line 1:\n  1: a (no line break after it)\nthe parser, 1 line(s) from line 1:\n  1: a\n"
    );
    // Only the first lines are shown, and how many more there are.
    let long = differing_lines("", &"x\n".repeat(50));
    assert_eq!(long.matches(": x\n").count(), 40, "{long}");
    assert!(long.ends_with("  40: x\n  and 10 more\n"), "{long}");
}

#[test]
fn the_reference_is_what_the_parser_says() {
    let out = Command::new(env!("CARGO_BIN_EXE_carbon"))
        .arg("reference")
        .env("CARBON_KEYRING", "off")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "carbon reference: {}\n{}",
        out.status,
        String::from_utf8_lossy(&out.stderr)
    );
    let now = String::from_utf8(out.stdout).unwrap();
    let file = std::fs::read_to_string(root().join("docs/reference.md")).unwrap();
    assert!(
        file == now,
        "docs/reference.md is stale: run `carbon reference > docs/reference.md` and patch the file in\n{}",
        differing_lines(&file, &now)
    );
}

#[test]
fn the_catalog_is_canonical_and_this_carbons() {
    let bytes = std::fs::read_to_string(root().join("api/catalog.json")).unwrap();
    let r = carbon_cli::catalog::check(&bytes, carbon_cli::mcp::MCP_API_VERSION);
    assert!(r.failures.is_empty(), "api/catalog.json: {:?}", r.failures);
}

/// carbon-scm ITEM-2: every argument `trees.materialize` declares in the
/// catalog this carbon carries has a `carbon materialize` flag, or is named
/// here with what stands in for it.
#[test]
fn every_trees_materialize_argument_has_a_materialize_flag() {
    use clap::CommandFactory as _;
    const COVERED: &[(&str, &str)] = &[
        ("path_or_id", "--tree"),
        ("workspace", "--workspace"),
        ("instance", "--instance"),
        ("revision_id", "--revision"),
        ("snapshot_id", "--snapshot and --cut"),
        ("limit", "the client pages the answer itself"),
        ("offset", "the client pages the answer itself"),
        (
            "url_ttl_seconds",
            "the client fetches every URL as it answers",
        ),
        (
            "trunk_revision_id",
            "the client refuses pages that are not of one tree",
        ),
    ];
    let v: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(root().join("api/catalog.json")).unwrap())
            .unwrap();
    let tool = v["tools"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["name"] == "trees.materialize")
        .unwrap();
    let cmd = carbon_cli::cli::Cli::command();
    let materialize = cmd.find_subcommand("materialize").unwrap();
    let flags: Vec<String> = materialize
        .get_arguments()
        .filter_map(|a| a.get_long().map(str::to_owned))
        .collect();
    let mut missing = Vec::new();
    for arg in tool["inputSchema"]["properties"]
        .as_object()
        .unwrap()
        .keys()
    {
        if COVERED.iter().any(|(a, _)| a == arg) {
            continue;
        }
        let flag = arg.replace('_', "-");
        if !flags.contains(&flag) {
            missing.push(format!("{arg} (--{flag})"));
        }
    }
    assert!(
        missing.is_empty(),
        "trees.materialize declares arguments carbon materialize has no flag for: {}",
        missing.join(", ")
    );
}

#[test]
fn the_catalog_is_exactly_the_scm_tools() {
    // ADR-0009 D1, D4: the Carbon MCP API is the SCM tools of specification
    // chapter 8.2, with no resource and no prompt.
    let v: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(root().join("api/catalog.json")).unwrap())
            .unwrap();
    let mut names: Vec<&str> = v["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap())
        .collect();
    names.sort();
    let mut want = carbon_cli::catalog::SCM_TOOLS.to_vec();
    want.sort();
    assert_eq!(names, want);
    assert_eq!(v["prompts"], serde_json::json!([]));
    assert_eq!(
        v["resources"],
        serde_json::json!({"resources": [], "templates": []})
    );
    assert!(
        !std::fs::read_to_string(root().join("api/catalog.json"))
            .unwrap()
            .contains("carbon-scm.com/api")
    );
}

/// carbon-scm DEC-4 CLAUSE-107 (ADR-0004 D6, Update of 2026-12-20; ADR-0009,
/// Update of the same date, second; zaru ITEM-1057): the catalog this carbon
/// carries states the specification, where each SCM tool is stated in a
/// `carbon-tool` block, and is never a capture from a server. carbon-scm.com's
/// `scripts/spec-catalog.mjs` generates it, or it is written from the
/// specification and compared with it. Its `server` names the specification.
#[test]
fn the_catalog_is_stated_from_the_specification() {
    let v: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(root().join("api/catalog.json")).unwrap())
            .unwrap();
    assert_eq!(v["server"], serde_json::json!({"name": "carbon-scm-spec"}));
}

/// Carbon MCP API 5.1.0, as the specification states it (`spec/sources`): a
/// code tree has releases (carbon-scm ADR-0025), eight `releases.*` tools, and
/// a release is named by its number where a cut is. On 5.0.0, where a lane
/// names the items it serves, every write takes `dry_run` and a candidate
/// moves; on 4.4.0's `log_job` and 4.3.0's `fields`.
///
/// Carbon MCP API 4.2.0:
/// `clearances.request`, `lanes.land` and `trees.set_visibility` take an
/// optional `explanation` and `advice`, the words a person reads first.
///
/// Carbon MCP API 4.1.0 (Jeshua's word, carbon-scm ADR-0004 D7; carbon-scm
/// ITEM-49): the catalog of 4.0.0 as `carbon` 5.0.0 carries it, under a new
/// version, because release cut 4.0.0 carried another 4.0.0 catalog
/// (`2b13decd…`, without `trees.apply_patch`'s `replaces`) and two release
/// cuts carrying one version with different catalogs stop carbon-scm.com's
/// build (ADR-0004 D6). The tools, and so the hash, are 4.0.0's as
/// nuclear-notes serves it. Carbon MCP API 4.0.0 (carbon-scm ADR-0016,
/// DEC-16; the coordinator's MAJOR for batch 12): A person accepts every seat an agent makes or
/// retires: `tokens.spawn` takes `proposal`, and `seats.list` and `seats.get`
/// join the API. A render or push an `.archive-rules` row gates is prepared,
/// approved and run once (carbon-scm ADR-0010 D8): `archives.prepare`,
/// `archives.approve` and `archives.pending` join it, `archives.render` and
/// `archives.push` take `pending`, and `snapshots.list` takes
/// `candidates_awaiting`. `trees.apply_patch`'s upsert takes `replaces`
/// (carbon-scm ADR-0017). Published 2026-12-21 with the catalog the Carbon SCM
/// specification 4.0.0 states, which this is. On 3.6.0, where a tree resolution amends its row
/// (`lanes.resolve` takes `drop_entries`, 3.6.0), on 3.5.0's
/// `sessions.report_usage`, 3.4.0's `expected_composition_hash`, 3.3.0's lane
/// checkpoints, 3.2.0's spawn `brief`, 3.1.0's `tokens.renew`, 3.0.0's named
/// cuts, 2.1.0's child seats and 2.0.0's `lanes.resolve`, which requires
/// `computed_against`.
#[test]
fn the_catalog_is_api_5_1_0_where_a_code_tree_has_releases() {
    let v: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(root().join("api/catalog.json")).unwrap())
            .unwrap();
    assert_eq!(v["api_version"], "5.1.0");
    assert_eq!(
        v["catalog_sha256"],
        "1db761d5f6462ad8d7ae022e2e5754ce8fb31233ef0551002dbc40e772e27d5c"
    );
    let tool = |name: &str| {
        v["tools"]
            .as_array()
            .unwrap()
            .iter()
            .find(|t| t["name"] == name)
            .unwrap_or_else(|| panic!("{name} is in the catalog"))
            .clone()
    };
    for name in [
        "tokens.renew",
        "sessions.report_usage",
        "lanes.set_checkpoint",
        "lanes.unset_checkpoint",
        "seats.list",
        "seats.get",
        "archives.prepare",
        "archives.approve",
        "archives.pending",
        "lanes.link_item",
        "lanes.unlink_item",
        "releases.prepare",
        "releases.make",
        "releases.abandon",
        "releases.withdraw",
        "releases.pause",
        "releases.resume",
        "releases.get",
        "releases.list",
    ] {
        tool(name);
    }
    for (name, arg) in [
        ("archives.render", "pending"),
        ("archives.push", "pending"),
        ("snapshots.list", "candidates_awaiting"),
        ("lanes.resolve", "drop_entries"),
        ("lanes.land", "expected_composition_hash"),
        ("lanes.land", "explanation"),
        ("lanes.land", "advice"),
        ("clearances.request", "explanation"),
        ("clearances.request", "advice"),
        ("trees.set_visibility", "explanation"),
        ("trees.set_visibility", "advice"),
        ("trees.materialize", "through"),
        ("tokens.spawn", "brief"),
        ("lanes.get", "fields"),
        ("lanes.list", "fields"),
        ("lanes.conflicts", "fields"),
        ("archives.deploy_status", "log_job"),
        ("lanes.create", "items"),
        ("snapshots.prepare", "from"),
        ("archives.render", "candidate"),
        ("archives.render", "queue"),
        ("trees.put", "dry_run"),
        ("trees.get", "release"),
        ("trees.materialize", "release"),
        ("archives.render", "release"),
        ("archives.prepare", "release"),
        ("archives.verify", "release"),
        ("archives.deploy_status", "release"),
        ("lanes.drop_patch", "reason"),
    ] {
        assert!(
            tool(name)["inputSchema"]["properties"].get(arg).is_some(),
            "{name} takes {arg}"
        );
    }
    assert_eq!(
        tool("trees.apply_patch")["inputSchema"]["properties"]["operations"]["items"]["properties"]
            ["replaces"]["enum"],
        serde_json::json!(["generated", "vendored", "rewrite"]),
        "trees.apply_patch upserts take replaces"
    );
    let spawn = v["tools"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["name"] == "tokens.spawn")
        .unwrap();
    for arg in [
        "label",
        "proposal",
        "renew",
        "workspaces",
        "tools",
        "lifetime_seconds",
    ] {
        assert!(
            spawn["inputSchema"]["properties"].get(arg).is_some(),
            "tokens.spawn takes {arg}"
        );
    }
    let resolve = v["tools"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["name"] == "lanes.resolve")
        .unwrap();
    let required: Vec<&str> = resolve["inputSchema"]["required"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r.as_str().unwrap())
        .collect();
    assert!(required.contains(&"computed_against"), "{required:?}");
}

/// zaru ITEM-978: the number of SCM tools is `SCM_TOOLS.len()`, never written
/// by hand, so a lane that adds a tool edits only its own entries. The
/// changelog of `docs/api-catalog.md` is history: each version's count stays.
#[test]
fn the_scm_tool_count_is_written_nowhere_by_hand() {
    let n = carbon_cli::catalog::SCM_TOOLS.len();
    let pins = [
        format!("{n} SCM tools"),
        format!("the {n} tools"),
        format!("of the {n}"),
        format!("all {n}"),
        format!("tools: {n}"),
        format!("; {n}]"),
        format!("len(), {n})"),
    ];
    let mut files = vec![root().join("README.md")];
    for dir in ["src", "tests", "docs"] {
        for e in std::fs::read_dir(root().join(dir)).unwrap() {
            let p = e.unwrap().path();
            if p.extension().is_some_and(|x| x == "rs" || x == "md") {
                files.push(p);
            }
        }
    }
    let mut found = Vec::new();
    for p in files {
        let mut text = std::fs::read_to_string(&p).unwrap();
        if p.ends_with("docs/api-catalog.md") {
            text.truncate(text.find("## Changes by API version").unwrap());
        }
        for (i, line) in text.lines().enumerate() {
            if pins.iter().any(|pin| line.contains(pin.as_str())) {
                found.push(format!("{}:{}: {}", p.display(), i + 1, line.trim()));
            }
        }
    }
    assert!(
        found.is_empty(),
        "the SCM tool count written by hand:\n{}",
        found.join("\n")
    );
}

#[test]
fn every_guide_page_is_listed_and_has_a_title() {
    let meta: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(root().join("docs/meta.json")).unwrap())
            .unwrap();
    let listed: Vec<&str> = meta["pages"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p.as_str().unwrap())
        .collect();
    let mut on_disk: Vec<String> = std::fs::read_dir(root().join("docs"))
        .unwrap()
        .filter_map(|e| {
            let name = e.unwrap().file_name().into_string().unwrap();
            name.strip_suffix(".md").map(str::to_owned)
        })
        .collect();
    on_disk.sort();
    let mut l: Vec<String> = listed.iter().map(|s| s.to_string()).collect();
    l.sort();
    assert_eq!(l, on_disk, "docs/meta.json must list every docs/*.md page");
    for p in listed {
        let text = std::fs::read_to_string(root().join(format!("docs/{p}.md"))).unwrap();
        assert!(
            text.starts_with("---\ntitle: "),
            "docs/{p}.md needs front matter"
        );
        for link in text.match_indices("](").map(|(i, _)| &text[i + 2..]) {
            let target = link.split(')').next().unwrap();
            if let Some(page) = target.split('#').next().and_then(|t| t.strip_suffix(".md")) {
                if !page.contains('/') {
                    assert!(
                        root().join(format!("docs/{page}.md")).exists(),
                        "docs/{p}.md links to a missing page {target}"
                    );
                }
            }
        }
    }
}

/// carbon-scm ADR-0004 (Update 2026-12-19): `cli-surface.json` is what the
/// parser says, so a release's surface cannot drift from its binary.
#[test]
fn the_cli_surface_is_what_the_parser_says() {
    let out = Command::new(env!("CARGO_BIN_EXE_carbon"))
        .args(["reference", "--surface"])
        .env("CARBON_KEYRING", "off")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "carbon reference --surface: {}\n{}",
        out.status,
        String::from_utf8_lossy(&out.stderr)
    );
    let now = String::from_utf8(out.stdout).unwrap();
    let file = std::fs::read_to_string(root().join("cli-surface.json")).unwrap();
    assert!(
        file == now,
        "cli-surface.json is stale: run `carbon reference --surface > cli-surface.json` and patch the file in\n{}",
        differing_lines(&file, &now)
    );
}

/// Every command that runs declares its `--json` output, and every
/// declaration names a command that runs.
#[test]
fn every_command_declares_its_json_output() {
    use clap::CommandFactory as _;
    let s = carbon_cli::surface::surface(&carbon_cli::cli::Cli::command());
    let runnable = carbon_cli::surface::runnable(&s);
    let undeclared: Vec<&String> = runnable
        .iter()
        .filter(|c| carbon_cli::surface::output_of(c).is_none())
        .collect();
    assert!(
        undeclared.is_empty(),
        "no --json declaration in surface::OUTPUTS: {undeclared:?}"
    );
    let stray: Vec<&str> = carbon_cli::surface::OUTPUTS
        .iter()
        .map(|(p, _, _)| *p)
        .filter(|p| !runnable.iter().any(|r| r == p))
        .collect();
    assert!(stray.is_empty(), "declared, but no such command: {stray:?}");
}
