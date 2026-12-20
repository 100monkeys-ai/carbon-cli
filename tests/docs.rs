//! The published documents this crate carries stay true to the binary:
//! `docs/reference.md` is what `carbon reference` prints, and
//! `api/catalog.json` is a canonical Carbon MCP API catalog for this
//! carbon's version (ADR-0004 D6).

use std::path::Path;
use std::process::Command;

fn root() -> &'static Path {
    Path::new(env!("CARGO_MANIFEST_DIR"))
}

#[test]
fn the_reference_is_what_the_parser_says() {
    let out = Command::new(env!("CARGO_BIN_EXE_carbon"))
        .arg("reference")
        .env("CARBON_KEYRING", "off")
        .output()
        .unwrap();
    assert!(out.status.success());
    let now = String::from_utf8(out.stdout).unwrap();
    let file = std::fs::read_to_string(root().join("docs/reference.md")).unwrap();
    assert!(
        file == now,
        "docs/reference.md is stale: run `carbon reference > docs/reference.md` and patch the file in"
    );
}

#[test]
fn the_catalog_is_canonical_and_this_carbons() {
    let bytes = std::fs::read_to_string(root().join("api/catalog.json")).unwrap();
    let r = carbon_cli::catalog::check(&bytes, carbon_cli::mcp::MCP_API_VERSION);
    assert!(r.failures.is_empty(), "api/catalog.json: {:?}", r.failures);
}

#[test]
fn the_catalog_is_exactly_the_73_scm_tools() {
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

/// Carbon MCP API 2.1.0 (Carbon Forge ADR-0234 D1, D2): the catalog this
/// carbon carries is the one nuclear-notes serves with child seats, pinned by
/// its hash: `tokens.spawn` and `tokens.end_spawn` added to 2.0.0, in which
/// `lanes.resolve` requires `computed_against`, the trunk revision a
/// resolution was computed from. Carbon Forge ADR-0235 on code trees (zaru
/// ITEM-900) shares 2.1.0: `trees.put` and `trees.apply_patch` name each
/// whole entry's base in `expected_entries`.
#[test]
fn the_catalog_is_api_2_1_0_with_spawn_whose_resolve_requires_computed_against() {
    let v: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(root().join("api/catalog.json")).unwrap())
            .unwrap();
    assert_eq!(v["api_version"], "2.1.0");
    assert_eq!(
        v["catalog_sha256"],
        "c23bb0d76623c42d9686a66d30b01ae204162c8da6142061594fde659dc330f8"
    );
    let spawn = v["tools"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["name"] == "tokens.spawn")
        .unwrap();
    for arg in ["label", "renew", "workspaces", "tools", "lifetime_seconds"] {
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
