//! `carbon upgrade` and the major-version refusal (zaru ITEM-903; carbon-scm
//! ADR-0004 D4 and its Update of 2026-12-19, "upgrading, and comparing
//! versions"): the refusal names the release that speaks the server's MAJOR
//! and the one command to run, with a stable code under `--json`, and
//! `carbon upgrade` installs a release checked against its SHA256SUMS.
//!
//! The server is one MAJOR ahead of this carbon (a 2.x carbon facing a 3.x
//! server, while this carbon speaks 2.x), so the tests hold at every version.

mod common;

use std::io::Write as _;
use std::process::{Command, Output};

use carbon_cli::release;
use common::{CARBON_TOOLS, Mock, TOKEN, echo, static_site};
use serde_json::{Value, json};

struct Run {
    code: i32,
    stdout: String,
    stderr: String,
}

async fn carbon(server: &str, site: &str, args: &[&str]) -> Run {
    let server = server.to_string();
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
            .env_remove("CARBON_INSTANCE")
            .env_remove("CARBON_PROFILE")
            .env("CARBON_SERVER", &server)
            .env("CARBON_TOKEN", TOKEN)
            .env("CARBON_KEYRING", "off")
            .env("CARBON_CONFIG", dir.path().join("config.toml"))
            .env("CARBON_CACHE_DIR", dir.path().join("cache"))
            .env("CARBON_SITE_URL", &site)
            .output()
            .unwrap();
        let out = String::from_utf8_lossy(&stdout).into_owned();
        if status.success() {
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

/// This carbon's Carbon MCP API MAJOR.
fn major() -> u64 {
    carbon_cli::mcp::parse_semver(carbon_cli::mcp::MCP_API_VERSION)
        .unwrap()
        .0
}

/// A release entry whose assets are served under `/dl/<version>/` on `site`.
fn entry(site: &str, version: &str, api: &str) -> Value {
    json!({
        "version": version,
        "api_version": api,
        "date": "2026-12-20T00:00:00Z",
        "cut": version,
        "assets_url": format!("{site}/dl/{version}/"),
        "notes": format!("## {version}\n"),
        "surface": null,
    })
}

fn index(releases: Vec<Value>) -> Vec<u8> {
    serde_json::to_vec(&json!({"format": release::INDEX_FORMAT, "releases": releases})).unwrap()
}

/// This platform's release asset for `version`, holding `binary` where the
/// release workflow puts it.
fn asset(version: &str, binary: &[u8]) -> (String, Vec<u8>) {
    let platform = release::platform().expect("a platform releases are built for");
    let name = release::asset_name(version, platform);
    let inner = release::binary_in_asset(version, platform);
    let bytes = if name.ends_with(".zip") {
        let mut buf = std::io::Cursor::new(Vec::new());
        let mut z = zip::ZipWriter::new(&mut buf);
        let opts = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated);
        z.start_file(inner, opts).unwrap();
        z.write_all(binary).unwrap();
        z.start_file(format!("carbon-{version}-{platform}/LICENSE"), opts)
            .unwrap();
        z.write_all(b"Apache-2.0").unwrap();
        z.finish().unwrap();
        buf.into_inner()
    } else {
        let gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        let mut t = tar::Builder::new(gz);
        let mut add = |path: &str, data: &[u8], mode: u32| {
            let mut h = tar::Header::new_gnu();
            h.set_size(data.len() as u64);
            h.set_mode(mode);
            h.set_cksum();
            t.append_data(&mut h, path, data).unwrap();
        };
        add(
            &format!("carbon-{version}-{platform}/LICENSE"),
            b"Apache-2.0",
            0o644,
        );
        add(&inner, binary, 0o755);
        t.into_inner().unwrap().finish().unwrap()
    };
    (name, bytes)
}

/// A site holding the index and, for each `(version, binary)`, its asset and
/// a SHA256SUMS listing it (`sums_of` overrides the bytes the sums are of).
async fn site_with(
    releases: impl Fn(&str) -> Vec<Value>,
    assets: &[(&str, &[u8])],
    sums_of: Option<&[u8]>,
) -> String {
    let files: common::Files = Default::default();
    let site = static_site(files.clone()).await;
    let mut f = files.lock().unwrap();
    for (version, binary) in assets {
        let (name, bytes) = asset(version, binary);
        let summed = sums_of.map_or_else(|| bytes.clone(), <[u8]>::to_vec);
        let sums = format!(
            "{}  {name}\n{}  carbon-{version}-other.tar.gz\n",
            release::sha256_hex(&summed),
            "0".repeat(64)
        );
        f.insert(format!("/dl/{version}/{name}"), bytes);
        f.insert(format!("/dl/{version}/SHA256SUMS"), sums.into_bytes());
    }
    f.insert("/cli/releases.json".into(), index(releases(&site)));
    drop(f);
    site
}

fn next_major() -> String {
    format!("{}.0.0", major() + 1)
}

#[tokio::test]
async fn the_refusal_names_the_release_and_the_command_before_ignore_version() {
    let next = next_major();
    let site = site_with(
        |s| {
            vec![
                entry(s, "1.11.0", "1.18.1"),
                entry(s, "2.0.0", &format!("{}.0.0", major())),
                entry(s, &next, &next),
            ]
        },
        &[],
        None,
    )
    .await;
    let mock = Mock::builder()
        .tools(CARBON_TOOLS)
        .server_version(Some(&next))
        .start(|_, _| echo())
        .await;
    let r = carbon(&mock.url, &site, &["-w", "ws", "lane", "get", "x"]).await;
    assert_eq!(r.code, 1, "{}", r.stderr);
    let cmd = format!("carbon upgrade --to {next}");
    let up = r
        .stderr
        .find(&cmd)
        .unwrap_or_else(|| panic!("{}", r.stderr));
    let ign = r.stderr.find("--ignore-version").expect(&r.stderr);
    assert!(up < ign, "the upgrade comes first: {}", r.stderr);
    assert!(r.stderr.contains("own risk"), "{}", r.stderr);
    assert!(mock.tool_calls().is_empty());

    let r = carbon(
        &mock.url,
        &site,
        &["-w", "ws", "--json", "lane", "get", "x"],
    )
    .await;
    assert_eq!(r.code, 1);
    let v: Value = serde_json::from_str(&r.stdout).expect(&r.stdout);
    assert_eq!(v["code"], "api_major_mismatch");
    assert_eq!(v["server"], next.as_str());
    assert_eq!(v["client"], carbon_cli::mcp::MCP_API_VERSION);
    assert_eq!(v["upgrade_to"], next.as_str());
    assert_eq!(v["command"], cmd.as_str());
    assert!(v["error"].as_str().unwrap().contains(&cmd));
}

#[tokio::test]
async fn with_no_release_for_the_servers_major_the_refusal_says_so() {
    let next = next_major();
    let site = site_with(
        |s| vec![entry(s, "2.0.0", &format!("{}.0.0", major()))],
        &[],
        None,
    )
    .await;
    let mock = Mock::builder()
        .tools(CARBON_TOOLS)
        .server_version(Some(&next))
        .start(|_, _| echo())
        .await;
    let r = carbon(
        &mock.url,
        &site,
        &["-w", "ws", "--json", "lane", "get", "x"],
    )
    .await;
    assert_eq!(r.code, 1);
    let v: Value = serde_json::from_str(&r.stdout).expect(&r.stdout);
    assert_eq!(v["code"], "api_major_mismatch");
    assert_eq!(v["upgrade_to"], Value::Null);
    assert_eq!(v["command"], Value::Null);
    assert!(
        r.stderr.contains(&format!(
            "No carbon release speaks Carbon MCP API {}.x yet",
            major() + 1
        )),
        "{}",
        r.stderr
    );
}

#[tokio::test]
async fn upgrade_installs_the_release_for_the_servers_major_and_checks_it() {
    let next = next_major();
    let older = format!("{}.9.0", major() + 1);
    let site = site_with(
        |s| {
            vec![
                entry(s, "2.0.0", &format!("{}.0.0", major())),
                entry(s, &next, &next),
                entry(s, &older, &next),
                entry(s, "99.0.0", "99.0.0"),
            ]
        },
        &[(&older, b"#!new carbon binary\n")],
        None,
    )
    .await;
    let mock = Mock::builder()
        .tools(CARBON_TOOLS)
        .server_version(Some(&next))
        .start(|_, _| echo())
        .await;
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("carbon");
    std::fs::write(&target, b"old").unwrap();
    let t = target.to_str().unwrap();
    // No --to: the newest release whose API has the server's MAJOR.
    let r = carbon(&mock.url, &site, &["upgrade", "--path", t, "--json"]).await;
    assert_eq!(r.code, 0, "{}", r.stderr);
    let v: Value = serde_json::from_str(&r.stdout).expect(&r.stdout);
    assert_eq!(v["to"], older.as_str());
    assert_eq!(v["installed"], true);
    assert_eq!(v["signed"], false);
    assert_eq!(std::fs::read(&target).unwrap(), b"#!new carbon binary\n");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = std::fs::metadata(&target).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o755);
    }
    // The human output says plainly that releases are not signed.
    std::fs::write(&target, b"old").unwrap();
    let r = carbon(&mock.url, &site, &["upgrade", "--to", &older, "--path", t]).await;
    assert_eq!(r.code, 0, "{}", r.stderr);
    assert!(r.stdout.contains("matches SHA256SUMS"), "{}", r.stdout);
    assert!(r.stdout.contains("not signed"), "{}", r.stdout);
    assert_eq!(std::fs::read(&target).unwrap(), b"#!new carbon binary\n");
}

#[tokio::test]
async fn upgrade_refuses_an_asset_its_sums_do_not_match() {
    let v = "7.1.0";
    let site = site_with(
        |s| vec![entry(s, v, "7.0.0")],
        &[(v, b"tampered")],
        Some(b"what the release published"),
    )
    .await;
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("carbon");
    std::fs::write(&target, b"old").unwrap();
    let r = carbon(
        "http://127.0.0.1:9/api/mcp",
        &site,
        &["upgrade", "--to", v, "--path", target.to_str().unwrap()],
    )
    .await;
    assert_eq!(r.code, 1, "{}", r.stdout);
    assert!(r.stderr.contains("refusing to install it"), "{}", r.stderr);
    assert_eq!(std::fs::read(&target).unwrap(), b"old");
    assert_eq!(
        std::fs::read_dir(dir.path()).unwrap().count(),
        1,
        "nothing left beside the binary"
    );
}

#[tokio::test]
async fn upgrade_names_the_releases_when_the_version_is_unknown() {
    let site = site_with(|s| vec![entry(s, "2.0.0", "2.0.0")], &[], None).await;
    let r = carbon(
        "http://127.0.0.1:9/api/mcp",
        &site,
        &["upgrade", "--to", "5.5.5", "--path", "/nonexistent/carbon"],
    )
    .await;
    assert_eq!(r.code, 1);
    assert!(r.stderr.contains("no carbon release 5.5.5"), "{}", r.stderr);
    assert!(r.stderr.contains("2.0.0"), "{}", r.stderr);
}
