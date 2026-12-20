//! Comparing versions before upgrading (zaru ITEM-904; carbon-scm ADR-0004,
//! Update 2026-12-19): `carbon api diff --from/--to` between two Carbon MCP
//! API versions as carbon-scm.com serves them, and `carbon changes` between
//! two carbon releases, each change marked breaking or compatible, exit 3 on
//! any breaking change. The site here is a local fixture: no test reaches the
//! network.

mod common;

use std::process::{Command, Output};

use carbon_cli::{catalog, release};
use clap::CommandFactory as _;
use common::static_site;
use serde_json::{Value, json};

struct Run {
    code: i32,
    stdout: String,
    stderr: String,
}

async fn carbon(site: &str, args: &[&str]) -> Run {
    let site = site.to_string();
    let args: Vec<String> = args.iter().map(|s| s.to_string()).collect();
    tokio::task::spawn_blocking(move || {
        let dir = tempfile::tempdir().unwrap();
        let Output {
            status,
            stdout,
            stderr,
        } = Command::new(env!("CARGO_BIN_EXE_carbon"))
            .args(&args)
            .env_remove("CARBON_WORKSPACE")
            .env_remove("CARBON_TREE")
            .env_remove("CARBON_PROFILE")
            .env("CARBON_SERVER", "http://127.0.0.1:9/api/mcp")
            .env("CARBON_KEYRING", "off")
            .env("CARBON_CONFIG", dir.path().join("config.toml"))
            .env("CARBON_CACHE_DIR", dir.path().join("cache"))
            .env("CARBON_SITE_URL", &site)
            .output()
            .unwrap();
        let out = String::from_utf8_lossy(&stdout).into_owned();
        if status.success() || status.code() == Some(3) {
            common::check_json_shape(&args, &out);
        }
        Run {
            code: status.code().unwrap_or(-1),
            stdout: out,
            stderr: String::from_utf8_lossy(&stderr).into_owned(),
        }
    })
    .await
    .unwrap()
}

fn tool(name: &str, props: Value, required: &[&str]) -> Value {
    json!({
        "name": name,
        "description": format!("{name}."),
        "annotations": {},
        "inputSchema": {"type": "object", "additionalProperties": false, "properties": props, "required": required},
    })
}

/// A canonical catalog of these tools, as the site serves it.
fn served(version: &str, tools: Vec<Value>) -> Vec<u8> {
    let mut cat = json!({
        "format": catalog::FORMAT,
        "api_version": version,
        "protocol_version": "2025-11-25",
        "server": {"name": "carbon-forge", "version": version},
        "tools": tools,
        "resources": {"resources": [], "templates": []},
        "prompts": [],
    });
    cat["catalog_sha256"] = json!(catalog::surface_hash(&cat));
    catalog::pretty(&catalog::sort_keys(&cat)).into_bytes()
}

fn resolve(computed_against_required: bool) -> Value {
    let mut req = vec!["label", "patch_id"];
    if computed_against_required {
        req.push("computed_against");
    }
    tool(
        "lanes.resolve",
        json!({
            "label": {"type": "string"},
            "patch_id": {"type": "string", "format": "uuid"},
            "computed_against": {"anyOf": [{"type": "integer"}, {"type": "null"}], "description": "The trunk revision."},
            "note": {"type": "string", "maxLength": 1024},
        }),
        &req,
    )
}

fn trees_get(note: &str) -> Value {
    let mut t = tool(
        "trees.get",
        json!({"path_or_id": {"type": "string"}, "limit": {"type": "integer", "maximum": 500}}),
        &["path_or_id"],
    );
    t["description"] = json!(note);
    t
}

fn spawn_tools() -> Vec<Value> {
    vec![
        tool(
            "tokens.spawn",
            json!({"seat": {"type": "string"}}),
            &["seat"],
        ),
        tool(
            "tokens.end_spawn",
            json!({"token_id": {"type": "string"}}),
            &["token_id"],
        ),
    ]
}

/// This carbon's surface with `carbon patch --overwrite`, as a release before
/// ITEM-900 carried it.
fn surface_with_overwrite() -> Value {
    let mut s = carbon_cli::surface::surface(&carbon_cli::cli::Cli::command());
    for c in s["commands"].as_array_mut().unwrap() {
        if c["command"] == "carbon patch" {
            c["args"].as_array_mut().unwrap().push(json!({
                "name": "--overwrite", "required": false, "takes_value": false, "multiple": false
            }));
        }
    }
    s
}

async fn site() -> String {
    let files: common::Files = Default::default();
    let base = static_site(files.clone()).await;
    let now = carbon_cli::surface::surface(&carbon_cli::cli::Cli::command());
    let rel = |v: &str, api: &str, surface: Option<&str>, notes: &str| {
        json!({
            "version": v, "api_version": api, "date": "2026-12-19T18:12:40Z", "cut": v,
            "assets_url": format!("{base}/dl/{v}/"), "notes": notes, "surface": surface,
        })
    };
    let index = json!({"format": release::INDEX_FORMAT, "releases": [
        rel("1.11.0", "1.18.1", None, "### Features\n- grant profiles"),
        rel("2.0.0", "2.0.0", None, "### Breaking\n- lanes.resolve requires computed_against"),
        rel("2.1.0", "2.1.0", Some("/cli/surface-2.1.0.json"), "### Features\n- carbon spawn"),
        rel("2.2.0", "2.1.0", Some("/cli/surface-2.2.0.json"), "### Breaking\n- carbon patch --overwrite is gone"),
    ]});
    let mut f = files.lock().unwrap();
    f.insert(
        "/cli/releases.json".into(),
        serde_json::to_vec(&index).unwrap(),
    );
    f.insert(
        "/api/carbon-mcp-api-1.18.1.json".into(),
        served("1.18.1", vec![resolve(false), trees_get("Read a tree.")]),
    );
    f.insert(
        "/api/carbon-mcp-api-2.0.0.json".into(),
        served("2.0.0", vec![resolve(true), trees_get("Read a code tree.")]),
    );
    let mut t210 = vec![resolve(true), trees_get("Read a code tree.")];
    t210.extend(spawn_tools());
    f.insert(
        "/api/carbon-mcp-api-2.1.0.json".into(),
        served("2.1.0", t210),
    );
    f.insert(
        "/cli/surface-2.1.0.json".into(),
        serde_json::to_vec(&surface_with_overwrite()).unwrap(),
    );
    f.insert(
        "/cli/surface-2.2.0.json".into(),
        serde_json::to_vec(&now).unwrap(),
    );
    drop(f);
    base
}

#[tokio::test]
async fn api_diff_between_two_versions_reports_spawn_added_and_compatible() {
    let site = site().await;
    let r = carbon(&site, &["api", "diff", "--from", "2.0.0", "--to", "2.1.0"]).await;
    assert_eq!(r.code, 0, "{}{}", r.stdout, r.stderr);
    assert!(
        r.stdout.contains("+ compatible tokens.spawn: tool added"),
        "{}",
        r.stdout
    );
    assert!(
        r.stdout
            .contains("+ compatible tokens.end_spawn: tool added"),
        "{}",
        r.stdout
    );
    assert!(
        r.stdout.contains("2.0.0 -> 2.1.0: compatible"),
        "{}",
        r.stdout
    );

    let r = carbon(
        &site,
        &["api", "diff", "--from", "2.0.0", "--to", "2.1.0", "--json"],
    )
    .await;
    assert_eq!(r.code, 0, "{}", r.stderr);
    let v: Value = serde_json::from_str(&r.stdout).unwrap();
    assert_eq!(v["breaking"], false);
    let added: Vec<&str> = v["changes"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|c| c["mark"] == "+")
        .map(|c| c["subject"].as_str().unwrap())
        .collect();
    assert_eq!(added, ["tokens.end_spawn", "tokens.spawn"]);
}

#[tokio::test]
async fn api_diff_marks_a_newly_required_argument_breaking_and_exits_3() {
    let site = site().await;
    let r = carbon(&site, &["api", "diff", "--from", "1.18.1", "--to", "2.0.0"]).await;
    assert_eq!(r.code, 3, "{}{}", r.stdout, r.stderr);
    assert!(
        r.stdout
            .contains("~ breaking   lanes.resolve.computed_against: argument now required"),
        "{}",
        r.stdout
    );
    // A description is a PATCH: compatible.
    assert!(
        r.stdout
            .contains("~ compatible trees.get: description changed"),
        "{}",
        r.stdout
    );
}

#[tokio::test]
async fn changes_from_1_11_0_to_2_0_0_reports_computed_against_as_breaking() {
    let site = site().await;
    let r = carbon(&site, &["changes", "--from", "1.11.0", "--to", "2.0.0"]).await;
    assert_eq!(r.code, 3, "{}{}", r.stdout, r.stderr);
    assert!(
        r.stdout
            .contains("lanes.resolve.computed_against: argument now required"),
        "{}",
        r.stdout
    );
    assert!(
        r.stdout.contains("breaking   lanes.resolve"),
        "{}",
        r.stdout
    );
    assert!(
        r.stdout
            .contains("CLI surface: not recorded for 1.11.0, 2.0.0"),
        "{}",
        r.stdout
    );
    assert!(
        r.stdout.contains("lanes.resolve requires computed_against"),
        "the notes of 2.0.0: {}",
        r.stdout
    );
    assert!(
        !r.stdout.contains("grant profiles"),
        "the notes of --from itself are not between: {}",
        r.stdout
    );

    let r = carbon(
        &site,
        &["changes", "--from", "1.11.0", "--to", "2.0.0", "--json"],
    )
    .await;
    assert_eq!(r.code, 3);
    let v: Value = serde_json::from_str(&r.stdout).unwrap();
    assert_eq!(v["breaking"], true);
    assert_eq!(v["surface"]["recorded"], false);
    assert_eq!(v["from_api_version"], "1.18.1");
    assert_eq!(v["to_api_version"], "2.0.0");
    assert!(
        v["api"]["changes"]
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c["subject"] == "lanes.resolve.computed_against" && c["breaking"] == true)
    );
    assert_eq!(v["notes"].as_array().unwrap().len(), 1);
}

#[tokio::test]
async fn changes_reports_a_removed_flag_from_the_cli_surfaces() {
    let site = site().await;
    // --to latest.
    let r = carbon(&site, &["changes", "--from", "2.1.0"]).await;
    assert_eq!(r.code, 3, "{}{}", r.stdout, r.stderr);
    assert!(r.stdout.contains("carbon 2.1.0 -> 2.2.0"), "{}", r.stdout);
    assert!(
        r.stdout
            .contains("- breaking   carbon patch --overwrite: removed"),
        "{}",
        r.stdout
    );
    assert!(
        r.stdout.contains("Carbon MCP API: no change"),
        "{}",
        r.stdout
    );
}

#[tokio::test]
async fn changes_with_no_difference_exits_0() {
    let site = site().await;
    let r = carbon(&site, &["changes", "--from", "2.2.0", "--to", "2.2.0"]).await;
    assert_eq!(r.code, 0, "{}{}", r.stdout, r.stderr);
    assert!(r.stdout.contains("CLI surface: no change"), "{}", r.stdout);
}

#[tokio::test]
async fn an_unknown_release_names_the_known_ones() {
    let site = site().await;
    let r = carbon(&site, &["changes", "--from", "0.9.0"]).await;
    assert_eq!(r.code, 1);
    assert!(r.stderr.contains("no carbon release 0.9.0"), "{}", r.stderr);
    assert!(
        r.stderr.contains("1.11.0, 2.0.0, 2.1.0, 2.2.0"),
        "{}",
        r.stderr
    );
}
