//! `carbon upgrade` and the major-version refusal (zaru ITEM-903; carbon-scm
//! ADR-0004 D4 and its Update of 2026-12-19, "upgrading, and comparing
//! versions"): the refusal names the release that speaks the server's MAJOR
//! and the one command to run, with a stable code under `--json`, and
//! `carbon upgrade` installs a release checked against its SHA256SUMS.
//!
//! The server is two MAJORs ahead of this carbon, which accepts its own MAJOR
//! and one beside it, so the tests hold at every version.

mod common;

use std::io::Write as _;
use std::path::{Path, PathBuf};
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
    carbon_at(
        Path::new(env!("CARGO_BIN_EXE_carbon")),
        None,
        server,
        site,
        args,
    )
    .await
}

/// Run the carbon at `exe`, with `path` as its whole `PATH` when given.
async fn carbon_at(
    exe: &Path,
    path: Option<&Path>,
    server: &str,
    site: &str,
    args: &[&str],
) -> Run {
    let exe = exe.to_path_buf();
    let path = path.map(Path::to_path_buf);
    let server = server.to_string();
    let site = site.to_string();
    let args: Vec<String> = args.iter().map(|s| s.to_string()).collect();
    tokio::task::spawn_blocking(move || {
        let dir = tempfile::tempdir().unwrap();
        let mut cmd = Command::new(&exe);
        if let Some(path) = &path {
            cmd.env("PATH", path);
        }
        let Output {
            status,
            stdout,
            stderr,
        } = cmd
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

/// A Carbon MCP API MAJOR this carbon does not accept.
fn foreign_major() -> u64 {
    major() + 2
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
    asset_carrying(version, binary, &[])
}

/// A program's file name on this platform.
fn program(name: &str) -> String {
    format!("{name}{}", std::env::consts::EXE_SUFFIX)
}

/// [`asset`], with these programs beside `carbon`, as the release workflow
/// packages the extensions a release names.
fn asset_carrying(
    version: &str,
    binary: &[u8],
    extensions: &[(String, &[u8])],
) -> (String, Vec<u8>) {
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
        for (file, data) in extensions {
            z.start_file(format!("carbon-{version}-{platform}/{file}"), opts)
                .unwrap();
            z.write_all(data).unwrap();
        }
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
        for (file, data) in extensions {
            add(&format!("carbon-{version}-{platform}/{file}"), data, 0o755);
        }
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

/// A site whose index lists one release, `version`, speaking this carbon's
/// API, whose asset carries `extensions` beside `binary`.
async fn site_carrying(version: &str, binary: &[u8], extensions: &[(String, &[u8])]) -> String {
    let files: common::Files = Default::default();
    let site = static_site(files.clone()).await;
    let api = carbon_cli::mcp::MCP_API_VERSION;
    let (name, bytes) = asset_carrying(version, binary, extensions);
    let sums = format!("{}  {name}\n", release::sha256_hex(&bytes));
    let mut f = files.lock().unwrap();
    f.insert(format!("/dl/{version}/{name}"), bytes);
    f.insert(format!("/dl/{version}/SHA256SUMS"), sums.into_bytes());
    f.insert(
        "/cli/releases.json".into(),
        index(vec![entry(&site, version, api)]),
    );
    drop(f);
    site
}

/// The extensions this carbon's release names (release/extensions.json).
fn named_extensions() -> Vec<String> {
    let file = concat!(env!("CARGO_MANIFEST_DIR"), "/release/extensions.json");
    let v: Value = serde_json::from_slice(&std::fs::read(file).unwrap()).unwrap();
    v["extensions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["name"].as_str().unwrap().to_string())
        .collect()
}

/// This carbon under a directory of its own, so an upgrade of the running
/// carbon replaces that name and never the one the other tests run.
fn installed_carbon() -> (tempfile::TempDir, PathBuf) {
    let built = Path::new(env!("CARGO_BIN_EXE_carbon"));
    let dir = tempfile::tempdir_in(built.parent().unwrap()).unwrap();
    let exe = dir.path().join(program("carbon"));
    if std::fs::hard_link(built, &exe).is_err() {
        std::fs::copy(built, &exe).unwrap();
    }
    (dir, exe)
}

fn next_major() -> String {
    format!("{}.0.0", foreign_major())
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
            foreign_major()
        )),
        "{}",
        r.stderr
    );
}

#[tokio::test]
async fn upgrade_installs_the_release_for_the_servers_major_and_checks_it() {
    let next = next_major();
    let older = format!("{}.9.0", foreign_major());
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

/// A release that accepts two MAJORs names both as `api_majors`, beside the
/// one version its catalog has (ADR-0004 D4, Update of 2026-12-29). It is
/// chosen for a server of either. An entry without the field, as every
/// release before it has, or with null, accepts its `api_version`'s MAJOR.
#[tokio::test]
async fn a_release_that_accepts_the_servers_major_beside_its_own_is_chosen() {
    let next = next_major();
    let own = format!("{}.0.0", major());
    let bridge = "98.1.0";
    let site = site_with(
        |s| {
            let mut two = entry(s, bridge, &own);
            two["api_majors"] = json!([major(), foreign_major()]);
            let mut none = entry(s, "98.3.0", &own);
            none["api_majors"] = Value::Null;
            vec![
                none,
                entry(s, "98.2.0", &own),
                two,
                entry(s, "98.0.0", &next),
            ]
        },
        &[(bridge, b"#!a carbon for both\n")],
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
    assert_eq!(v["upgrade_to"], bridge);

    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("carbon");
    std::fs::write(&target, b"old").unwrap();
    let t = target.to_str().unwrap();
    let r = carbon(&mock.url, &site, &["upgrade", "--path", t, "--json"]).await;
    assert_eq!(r.code, 0, "{}", r.stderr);
    let v: Value = serde_json::from_str(&r.stdout).expect(&r.stdout);
    assert_eq!(v["to"], bridge);
    assert_eq!(std::fs::read(&target).unwrap(), b"#!a carbon for both\n");
}

/// carbon-scm ITEM-45: a release carries its extensions beside `carbon`
/// (ADR-0009 U6), so an upgrade that installed `carbon` alone would leave
/// `carbon <name>` with nothing to run, or with the last release's program.
#[tokio::test]
async fn upgrade_installs_the_extensions_the_release_carries() {
    let v = "7.1.0";
    let ext = program("carbon-xyz");
    let site = site_carrying(v, b"new carbon", &[(ext.clone(), b"new extension")]).await;
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join(program("carbon"));
    std::fs::write(&target, b"old").unwrap();
    std::fs::write(dir.path().join(&ext), b"old extension").unwrap();
    let args = ["upgrade", "--to", v, "--path", target.to_str().unwrap()];
    let r = carbon("http://127.0.0.1:9/api/mcp", &site, &args).await;
    assert_eq!(r.code, 0, "{}", r.stderr);
    assert!(r.stdout.contains("carbon-xyz installed at"), "{}", r.stdout);
    assert!(
        r.stdout.contains("PATH"),
        "it says when PATH does not find the extension: {}",
        r.stdout
    );
    assert_eq!(std::fs::read(&target).unwrap(), b"new carbon");
    assert_eq!(
        std::fs::read(dir.path().join(&ext)).unwrap(),
        b"new extension"
    );
    // On Windows each file it replaces stays beside the new one as `<name>.old`.
    let files = std::fs::read_dir(dir.path())
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .filter(|name| !(cfg!(windows) && name.ends_with(".old")))
        .count();
    assert_eq!(files, 2, "the programs, and no other file of the archive");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = std::fs::metadata(dir.path().join(&ext))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o755);
    }
    let mut json_args = args.to_vec();
    json_args.push("--json");
    let r = carbon("http://127.0.0.1:9/api/mcp", &site, &json_args).await;
    assert_eq!(r.code, 0, "{}", r.stderr);
    let out: Value = serde_json::from_str(&r.stdout).expect(&r.stdout);
    assert_eq!(out["extensions"][0]["name"], "xyz");
    assert_eq!(out["extensions"][0]["on_path"], false);
}

/// A carbon installed by an older `carbon upgrade`, or by cargo, stands
/// alone: upgrading to the release already in use adds what it lacks.
#[tokio::test]
async fn upgrade_to_the_release_in_use_adds_the_extensions_it_lacks() {
    let named = named_extensions();
    let Some(first) = named.first() else {
        return;
    };
    let current = env!("CARGO_PKG_VERSION");
    let files: Vec<(String, &[u8])> = named
        .iter()
        .map(|n| (program(&format!("carbon-{n}")), &b"an extension"[..]))
        .collect();
    let site = site_carrying(current, b"never installed", &files).await;
    let (dir, exe) = installed_carbon();
    let empty = tempfile::tempdir().unwrap();
    let nowhere = "http://127.0.0.1:9/api/mcp";
    // The command that is missing says how to get it, before and after.
    let r = carbon_at(&exe, Some(empty.path()), nowhere, &site, &[first.as_str()]).await;
    assert_eq!(r.code, 2, "{}", r.stderr);
    assert!(r.stderr.contains("`carbon upgrade`"), "{}", r.stderr);
    let args = ["upgrade", "--to", current, "--json"];
    let r = carbon_at(&exe, Some(empty.path()), nowhere, &site, &args).await;
    assert_eq!(r.code, 0, "{}", r.stderr);
    let out: Value = serde_json::from_str(&r.stdout).expect(&r.stdout);
    assert_eq!(out["installed"], true);
    for (file, data) in &files {
        assert_eq!(&std::fs::read(dir.path().join(file)).unwrap(), data);
    }
    assert_ne!(
        std::fs::metadata(&exe).unwrap().len(),
        b"never installed".len() as u64,
        "carbon is this release already, and stays"
    );
    let r = carbon_at(&exe, Some(empty.path()), nowhere, &site, &[first.as_str()]).await;
    assert_eq!(r.code, 2, "{}", r.stderr);
    assert!(r.stderr.contains("not on PATH"), "{}", r.stderr);
    // With nothing missing there is nothing to do.
    let r = carbon_at(&exe, Some(empty.path()), nowhere, &site, &args).await;
    assert_eq!(r.code, 0, "{}", r.stderr);
    let out: Value = serde_json::from_str(&r.stdout).expect(&r.stdout);
    assert_eq!(out["installed"], false);
}

/// carbon-scm ITEM-46: the index lacks a release until the site is deployed,
/// and the newest it lists is then older than the carbon that reads it.
#[tokio::test]
async fn upgrade_without_a_version_never_installs_an_older_release() {
    let api = carbon_cli::mcp::MCP_API_VERSION;
    let site = site_with(
        |s| vec![entry(s, "0.0.1", api)],
        &[("0.0.1", b"an older carbon")],
        None,
    )
    .await;
    let mock = Mock::builder()
        .tools(CARBON_TOOLS)
        .server_version(Some(api))
        .start(|_, _| echo())
        .await;
    let (_dir, exe) = installed_carbon();
    let r = carbon_at(&exe, None, &mock.url, &site, &["upgrade", "--json"]).await;
    assert_eq!(r.code, 0, "{}", r.stderr);
    let out: Value = serde_json::from_str(&r.stdout).expect(&r.stdout);
    assert_eq!(out["installed"], false);
    assert_eq!(out["to"], "0.0.1");
    assert_ne!(
        std::fs::metadata(&exe).unwrap().len(),
        b"an older carbon".len() as u64,
        "the running carbon is newer, and stays"
    );
    let r = carbon_at(&exe, None, &mock.url, &site, &["upgrade"]).await;
    assert_eq!(r.code, 0, "{}", r.stderr);
    assert!(r.stdout.contains("newer than"), "{}", r.stdout);
    assert!(r.stdout.contains("--to 0.0.1"), "{}", r.stdout);
}

/// The same on a server of either MAJOR this carbon accepts: it works there,
/// so the older release the index still lists is no upgrade.
#[tokio::test]
async fn upgrade_never_goes_back_on_a_server_of_either_major() {
    for api in ["4.0.0", "5.0.0"] {
        let site = site_with(
            |s| vec![entry(s, "0.0.1", api)],
            &[("0.0.1", b"an older carbon")],
            None,
        )
        .await;
        let mock = Mock::builder()
            .tools(CARBON_TOOLS)
            .server_version(Some(api))
            .start(|_, _| echo())
            .await;
        let (_dir, exe) = installed_carbon();
        let r = carbon_at(&exe, None, &mock.url, &site, &["upgrade", "--json"]).await;
        assert_eq!(r.code, 0, "{api}: {}", r.stderr);
        let out: Value = serde_json::from_str(&r.stdout).expect(&r.stdout);
        assert_eq!(out["installed"], false, "{api}");
        assert_ne!(
            std::fs::metadata(&exe).unwrap().len(),
            b"an older carbon".len() as u64,
            "{api}: the running carbon stays"
        );
    }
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
