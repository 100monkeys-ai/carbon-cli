//! Releases of this CLI, read from the release index carbon-scm.com publishes
//! (carbon-scm ADR-0004, Update 2026-12-19 "upgrading, and comparing
//! versions").
//!
//! The site's build generates `/cli/releases.json` from the release cuts of
//! `repos/carbon-cli`. For each release it gives the version, the Carbon MCP API
//! version its `api/catalog.json` names, its date, its notes, and where its
//! assets are. `carbon upgrade` and the major-version refusal read it. The
//! binaries themselves download from GitHub Releases, each checked against the
//! release's `SHA256SUMS`. Releases are checksummed and **not signed**.

use std::collections::BTreeMap;
use std::io::Read as _;
use std::path::Path;
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::mcp::parse_semver;

/// Where the release index, the API catalogs and the CLI surfaces are served.
pub const SITE_URL: &str = "https://carbon-scm.com";
/// The environment variable that names another site (a mirror, or a test's).
pub const SITE_ENV: &str = "CARBON_SITE_URL";
/// The release index's format.
pub const INDEX_FORMAT: &str = "carbon-cli-releases/1";
/// The stable code of the major-version refusal (`--json`).
pub const MISMATCH_CODE: &str = "api_major_mismatch";
/// What every upgrade says about the integrity of what it installed.
pub const NOT_SIGNED: &str = "carbon releases are checksummed (SHA256SUMS), not signed: the checksum proves the download matches what the release published, not who published it";
/// The largest archive or binary `carbon upgrade` accepts.
const MAX_BYTES: u64 = 512 * 1024 * 1024;
/// The extensions this carbon's release carries, as its cut names them
/// (ADR-0009, Update of 2026-12-22, U6).
const EXTENSIONS: &str = include_str!("../release/extensions.json");

/// The site in use: `$CARBON_SITE_URL`, else carbon-scm.com, with no trailing `/`.
pub fn site() -> String {
    std::env::var(SITE_ENV)
        .ok()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| SITE_URL.to_string())
        .trim()
        .trim_end_matches('/')
        .to_string()
}

/// The release index's URL on a site.
pub fn index_url(site: &str) -> String {
    format!("{site}/cli/releases.json")
}

/// One release, as the index lists it.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Release {
    /// The CLI's own version, `X.Y.Z` (the release cut's name, no `v`).
    pub version: String,
    /// The Carbon MCP API version it speaks (its `api/catalog.json`).
    #[serde(default)]
    pub api_version: Option<String>,
    /// The MAJORs of that API whose servers it accepts (its
    /// `release/api-majors.json`), or none for a release cut before the file
    /// existed, which accepts `api_version`'s alone.
    #[serde(default)]
    pub api_majors: Option<Vec<u64>>,
    /// When it was cut (RFC 3339).
    #[serde(default)]
    pub date: Option<String>,
    /// The release cut's name (`X.Y.Z`, or `vX.Y.Z` before 2026-12-19).
    #[serde(default)]
    pub cut: Option<String>,
    /// The directory URL its assets and `SHA256SUMS` download from, ending in `/`.
    pub assets_url: String,
    /// The release cut's notes (`cuts.notes`), Markdown.
    #[serde(default)]
    pub notes: Option<String>,
    /// The path of its `cli-surface.json` on the site, or null for a release
    /// cut before the file existed ("not recorded").
    #[serde(default)]
    pub surface: Option<String>,
}

/// The release index.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Index {
    pub format: String,
    pub releases: Vec<Release>,
}

fn semver_of(r: &Release) -> Option<(u64, u64, u64)> {
    parse_semver(&r.version)
}

impl Release {
    /// Whether it works with a server of this Carbon MCP API MAJOR.
    pub fn accepts(&self, major: u64) -> bool {
        let own = self.api_version.as_deref().and_then(parse_semver);
        let named = self.api_majors.iter().flatten().any(|m| *m == major);
        named || own.is_some_and(|v| v.0 == major)
    }
}

impl Index {
    /// Parse and check an index document.
    pub fn parse(bytes: &[u8]) -> Result<Index> {
        let idx: Index =
            serde_json::from_slice(bytes).context("the release index is not the JSON expected")?;
        if idx.format != INDEX_FORMAT {
            bail!(
                "the release index is format {:?}, not {INDEX_FORMAT}",
                idx.format
            );
        }
        Ok(idx)
    }

    /// The release of this version (a leading `v` is ignored).
    pub fn find(&self, version: &str) -> Option<&Release> {
        let want = parse_semver(version)?;
        self.releases.iter().find(|r| semver_of(r) == Some(want))
    }

    /// The newest release that works with a server of this MAJOR.
    pub fn newest_speaking(&self, major: u64) -> Option<&Release> {
        self.releases
            .iter()
            .filter(|r| r.accepts(major))
            .filter(|r| semver_of(r).is_some())
            .max_by_key(|r| semver_of(r))
    }

    /// The newest release.
    pub fn latest(&self) -> Option<&Release> {
        self.releases
            .iter()
            .filter(|r| semver_of(r).is_some())
            .max_by_key(|r| semver_of(r))
    }

    /// The releases after `from` up to and including `to`, oldest first.
    pub fn between(&self, from: &str, to: &str) -> Vec<&Release> {
        let (Some(a), Some(b)) = (parse_semver(from), parse_semver(to)) else {
            return Vec::new();
        };
        let mut out: Vec<&Release> = self
            .releases
            .iter()
            .filter(|r| semver_of(r).is_some_and(|v| v > a && v <= b))
            .collect();
        out.sort_by_key(|r| semver_of(r));
        out
    }
}

/// The HTTP client for the site and for release assets.
pub fn http() -> Result<reqwest::Client> {
    reqwest::Client::builder()
        .user_agent(concat!("carbon/", env!("CARGO_PKG_VERSION")))
        .connect_timeout(Duration::from_secs(15))
        .timeout(Duration::from_secs(600))
        .build()
        .map_err(|e| anyhow!("cannot start an HTTP client: {e}"))
}

/// GET a URL's body; any status but 200 is an error naming the URL.
pub async fn get(http: &reqwest::Client, url: &str) -> Result<Vec<u8>> {
    let resp = http
        .get(url)
        .send()
        .await
        .map_err(|e| anyhow!("cannot read {url}: {e}"))?;
    let status = resp.status();
    if !status.is_success() {
        bail!("{url} answered HTTP {}", status.as_u16());
    }
    if resp.content_length().is_some_and(|n| n > MAX_BYTES) {
        bail!("{url} is larger than {MAX_BYTES} bytes");
    }
    let bytes = resp
        .bytes()
        .await
        .map_err(|e| anyhow!("cannot read {url}: {e}"))?;
    Ok(bytes.to_vec())
}

/// Read the release index from a site.
pub async fn index(http: &reqwest::Client, site: &str) -> Result<Index> {
    let url = index_url(site);
    let bytes = get(http, &url).await?;
    Index::parse(&bytes).with_context(|| format!("reading {url}"))
}

// ------------------------------------------------------------------ the refusal

/// The refusal of a server of another Carbon MCP API MAJOR (ADR-0004 D4, as
/// amended 2026-12-19): it names the release that speaks the server's MAJOR
/// and the one command that installs it, and `--ignore-version` second, as a
/// risk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Refusal {
    /// The server's Carbon MCP API version.
    pub server: String,
    /// The Carbon MCP API version this carbon speaks.
    pub client: String,
    /// The release to install: the newest whose API has the server's MAJOR.
    pub upgrade_to: Option<String>,
    /// Why the release index could not be read, when it could not.
    pub index_error: Option<String>,
}

impl Refusal {
    /// The one command that installs the release, when there is one.
    pub fn command(&self) -> Option<String> {
        self.upgrade_to
            .as_ref()
            .map(|v| format!("carbon upgrade --to {v}"))
    }

    /// The refusal's machine-readable fields (`--json`).
    pub fn fields(&self) -> Value {
        json!({
            "code": MISMATCH_CODE,
            "server": self.server,
            "client": self.client,
            "upgrade_to": self.upgrade_to,
            "command": self.command(),
        })
    }

    fn server_major(&self) -> String {
        parse_semver(&self.server).map_or_else(|| self.server.clone(), |v| format!("{}.x", v.0))
    }
}

impl std::fmt::Display for Refusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "the server speaks Carbon MCP API {}, a different major version from this carbon ({} speaks Carbon MCP API {}). ",
            self.server,
            env!("CARGO_PKG_VERSION"),
            self.client
        )?;
        match (&self.upgrade_to, &self.index_error) {
            (Some(v), _) => write!(
                f,
                "carbon {v} is the newest release that speaks Carbon MCP API {}; install it with `carbon upgrade --to {v}`.",
                self.server_major()
            )?,
            (None, Some(e)) => write!(
                f,
                "The release index could not be read ({e}), so no release is named; `carbon upgrade` picks one when it can read it."
            )?,
            (None, None) => write!(
                f,
                "No carbon release speaks Carbon MCP API {} yet ({}).",
                self.server_major(),
                index_url(&site())
            )?,
        }
        write!(
            f,
            " At your own risk, --ignore-version proceeds anyway: typed commands may then send calls this server refuses or reads differently."
        )
    }
}

impl std::error::Error for Refusal {}

/// The refusal for a server of another MAJOR, with the release to install
/// read from the index (one GET; a failure is reported, not raised).
pub async fn refusal(server: &str, client: &str) -> Refusal {
    let mut r = Refusal {
        server: server.to_string(),
        client: client.to_string(),
        upgrade_to: None,
        index_error: None,
    };
    let Some(major) = parse_semver(server).map(|v| v.0) else {
        return r;
    };
    let found = async {
        let http = http()?;
        index(&http, &site()).await
    }
    .await;
    match found {
        Ok(idx) => r.upgrade_to = idx.newest_speaking(major).map(|x| x.version.clone()),
        Err(e) => r.index_error = Some(format!("{e:#}")),
    }
    r
}

/// An error, with a major-version refusal anywhere in its chain replaced by
/// the [`Refusal`] that names the release to install.
pub async fn explain(e: anyhow::Error) -> anyhow::Error {
    let found = e.chain().find_map(|c| match c.downcast_ref() {
        Some(crate::mcp::McpError::Incompatible { server, client }) => {
            Some((server.clone(), client.clone()))
        }
        _ => None,
    });
    match found {
        Some((server, client)) => refusal(&server, &client).await.into(),
        None => e,
    }
}

// ------------------------------------------------------------------ assets

/// The target name of this platform's release asset (ADR-0002 D6), or None
/// where no binary is published.
pub fn platform() -> Option<&'static str> {
    if cfg!(all(target_os = "linux", target_arch = "x86_64")) {
        Some("x86_64-unknown-linux-musl")
    } else if cfg!(all(target_os = "linux", target_arch = "aarch64")) {
        Some("aarch64-unknown-linux-musl")
    } else if cfg!(target_os = "macos") {
        Some("universal-apple-darwin")
    } else if cfg!(all(windows, target_arch = "x86_64")) {
        Some("x86_64-pc-windows-msvc")
    } else {
        None
    }
}

/// The asset's file name: `carbon-X.Y.Z-<target>.tar.gz`, `.zip` on Windows.
pub fn asset_name(version: &str, platform: &str) -> String {
    let ext = if platform.contains("windows") {
        "zip"
    } else {
        "tar.gz"
    };
    format!("carbon-{version}-{platform}.{ext}")
}

/// The binary's path inside the asset.
pub fn binary_in_asset(version: &str, platform: &str) -> String {
    let exe = if platform.contains("windows") {
        "carbon.exe"
    } else {
        "carbon"
    };
    format!("carbon-{version}-{platform}/{exe}")
}

/// The names of the extensions this carbon's release carries: `<name>` for
/// the program `carbon-<name>`. `tests/release.rs` checks the file.
pub fn carried() -> Vec<String> {
    let v: Value = serde_json::from_str(EXTENSIONS).unwrap_or_default();
    v["extensions"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|e| e["name"].as_str().map(str::to_owned))
        .collect()
}

/// The file name of an extension's program, when `path` in an asset is one:
/// `carbon-<name>` directly in the asset's folder, `.exe` on Windows.
fn extension_file(path: &str, version: &str, platform: &str) -> Option<String> {
    let path = path.replace('\\', "/");
    let file = path
        .trim_start_matches("./")
        .strip_prefix(&format!("carbon-{version}-{platform}/"))?;
    let program = file.starts_with(crate::extension::PREFIX)
        && !file.contains('/')
        && (!platform.contains("windows") || file.ends_with(".exe"));
    program.then(|| file.to_string())
}

/// `SHA256SUMS` (`sha256sum` output) as file name → lowercase hex digest.
pub fn parse_sums(text: &str) -> BTreeMap<String, String> {
    text.lines()
        .filter_map(|l| {
            let (hash, name) = l.trim().split_once(char::is_whitespace)?;
            let name = name.trim_start().trim_start_matches('*');
            (hash.len() == 64 && hash.chars().all(|c| c.is_ascii_hexdigit()))
                .then(|| (name.to_string(), hash.to_ascii_lowercase()))
        })
        .collect()
}

/// SHA-256 as lowercase hex.
pub fn sha256_hex(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

/// Check an asset against `SHA256SUMS`: refused when the file does not list
/// it, or lists another digest. Answers the digest.
pub fn check_sum(sums: &str, asset: &str, bytes: &[u8]) -> Result<String> {
    let listed = parse_sums(sums);
    let Some(want) = listed.get(asset) else {
        bail!("SHA256SUMS does not list {asset}: refusing to install it");
    };
    let got = sha256_hex(bytes);
    if &got != want {
        bail!("{asset} hashes to {got}, but SHA256SUMS lists {want}: refusing to install it");
    }
    Ok(got)
}

/// The `carbon` binary out of a release asset (`.tar.gz` or `.zip`).
pub fn extract(asset: &str, bytes: &[u8], inner: &str) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    if asset.ends_with(".zip") {
        let mut z = zip::ZipArchive::new(std::io::Cursor::new(bytes))
            .with_context(|| format!("{asset} is not a zip archive"))?;
        let f = z
            .by_name(inner)
            .map_err(|_| anyhow!("{asset} holds no {inner}"))?;
        f.take(MAX_BYTES).read_to_end(&mut out)?;
        return Ok(out);
    }
    let gz = flate2::read::GzDecoder::new(bytes);
    let mut tar = tar::Archive::new(gz);
    for entry in tar
        .entries()
        .with_context(|| format!("{asset} is not a gzip tar archive"))?
    {
        let entry = entry.with_context(|| format!("reading {asset}"))?;
        let path = entry.path()?.to_string_lossy().replace('\\', "/");
        if path.trim_start_matches("./") == inner {
            entry.take(MAX_BYTES).read_to_end(&mut out)?;
            return Ok(out);
        }
    }
    bail!("{asset} holds no {inner}")
}

/// The extensions a release asset holds beside its `carbon`, each as its
/// file name and bytes; none in a release that carries none.
pub fn extensions_in_asset(
    asset: &str,
    bytes: &[u8],
    version: &str,
    platform: &str,
) -> Result<Vec<(String, Vec<u8>)>> {
    let mut found = Vec::new();
    if asset.ends_with(".zip") {
        let mut z = zip::ZipArchive::new(std::io::Cursor::new(bytes))
            .with_context(|| format!("{asset} is not a zip archive"))?;
        for i in 0..z.len() {
            let f = z.by_index(i).with_context(|| format!("reading {asset}"))?;
            let Some(file) = extension_file(f.name(), version, platform) else {
                continue;
            };
            let mut out = Vec::new();
            f.take(MAX_BYTES).read_to_end(&mut out)?;
            found.push((file, out));
        }
        return Ok(found);
    }
    let mut tar = tar::Archive::new(flate2::read::GzDecoder::new(bytes));
    for entry in tar
        .entries()
        .with_context(|| format!("{asset} is not a gzip tar archive"))?
    {
        let entry = entry.with_context(|| format!("reading {asset}"))?;
        if !entry.header().entry_type().is_file() {
            continue;
        }
        let path = entry.path()?.to_string_lossy().into_owned();
        let Some(file) = extension_file(&path, version, platform) else {
            continue;
        };
        let mut out = Vec::new();
        entry.take(MAX_BYTES).read_to_end(&mut out)?;
        found.push((file, out));
    }
    Ok(found)
}

/// Replace the file at `path` with `bytes`, atomically: written beside it,
/// made executable, then renamed over it. On Windows the running binary is
/// first moved aside to `<name>.old`, since a running executable cannot be
/// overwritten but can be renamed.
pub fn replace(path: &Path, bytes: &[u8]) -> Result<()> {
    use std::io::Write as _;
    let dir = path
        .parent()
        .filter(|d| !d.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let name = path
        .file_name()
        .ok_or_else(|| anyhow!("{} names no file", path.display()))?
        .to_string_lossy()
        .into_owned();
    let tmp = dir.join(format!(".{name}.upgrade-{}", std::process::id()));
    let written = (|| -> Result<()> {
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp)
            .with_context(|| format!("cannot write {}", tmp.display()))?;
        f.write_all(bytes)?;
        f.sync_all()?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o755))?;
        }
        Ok(())
    })();
    if let Err(e) = written {
        let _ = std::fs::remove_file(&tmp);
        return Err(e);
    }
    #[cfg(windows)]
    let aside = {
        let old = dir.join(format!("{name}.old"));
        let _ = std::fs::remove_file(&old);
        if path.exists() {
            if let Err(e) = std::fs::rename(path, &old) {
                let _ = std::fs::remove_file(&tmp);
                return Err(anyhow!("cannot move {} aside: {e}", path.display()));
            }
            Some(old)
        } else {
            None
        }
    };
    if let Err(e) = std::fs::rename(&tmp, path) {
        let _ = std::fs::remove_file(&tmp);
        #[cfg(windows)]
        if let Some(old) = aside {
            let _ = std::fs::rename(&old, path);
        }
        return Err(anyhow!("cannot replace {}: {e}", path.display()));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rel(version: &str, api: Option<&str>) -> Release {
        Release {
            version: version.into(),
            api_version: api.map(str::to_owned),
            api_majors: None,
            date: None,
            cut: Some(version.into()),
            assets_url: format!("https://example.invalid/{version}/"),
            notes: None,
            surface: None,
        }
    }

    #[test]
    fn the_newest_release_of_a_major_is_chosen() {
        let idx = Index {
            format: INDEX_FORMAT.into(),
            releases: vec![
                rel("1.11.0", Some("1.18.1")),
                rel("2.0.0", Some("2.0.0")),
                rel("2.10.0", Some("2.1.0")),
                rel("2.9.0", Some("2.1.0")),
                rel("3.0.0", Some("3.0.0")),
            ],
        };
        assert_eq!(idx.newest_speaking(2).unwrap().version, "2.10.0");
        assert_eq!(idx.newest_speaking(1).unwrap().version, "1.11.0");
        assert!(idx.newest_speaking(4).is_none());
        assert_eq!(idx.latest().unwrap().version, "3.0.0");
        assert_eq!(idx.find("v2.9.0").unwrap().version, "2.9.0");
        let b: Vec<&str> = idx
            .between("2.0.0", "3.0.0")
            .iter()
            .map(|r| r.version.as_str())
            .collect();
        assert_eq!(b, ["2.9.0", "2.10.0", "3.0.0"]);
    }

    #[test]
    fn a_release_that_accepts_two_majors_is_chosen_for_either() {
        let both = Release {
            api_majors: Some(vec![4, 5]),
            ..rel("5.6.0", Some("4.2.0"))
        };
        let mut idx = Index {
            format: INDEX_FORMAT.into(),
            releases: vec![rel("5.5.0", Some("4.1.0")), both],
        };
        assert_eq!(idx.newest_speaking(4).unwrap().version, "5.6.0");
        assert_eq!(idx.newest_speaking(5).unwrap().version, "5.6.0");
        assert!(idx.newest_speaking(3).is_none());
        assert!(idx.newest_speaking(6).is_none());
        // An index that names one MAJOR a release is read as before.
        idx.releases[1].api_majors = None;
        assert_eq!(idx.newest_speaking(4).unwrap().version, "5.6.0");
        assert!(idx.newest_speaking(5).is_none());
    }

    #[test]
    fn sums_are_read_as_sha256sum_writes_them() {
        let h = "a".repeat(64);
        let s = format!("{h}  carbon-1.0.0-x.tar.gz\n{h} *SHA-binary\nnot a line\n");
        let m = parse_sums(&s);
        assert_eq!(m.get("carbon-1.0.0-x.tar.gz"), Some(&h));
        assert_eq!(m.get("SHA-binary"), Some(&h));
        assert_eq!(m.len(), 2);
    }

    #[test]
    fn an_unlisted_or_different_asset_is_refused() {
        let bytes = b"binary";
        let good = format!("{}  a.tar.gz\n", sha256_hex(bytes));
        assert!(check_sum(&good, "a.tar.gz", bytes).is_ok());
        let e = check_sum(&good, "b.tar.gz", bytes).unwrap_err();
        assert!(e.to_string().contains("does not list b.tar.gz"), "{e}");
        let e = check_sum(&good, "a.tar.gz", b"other").unwrap_err();
        assert!(e.to_string().contains("refusing"), "{e}");
    }

    #[test]
    fn the_refusal_names_the_release_and_the_command_first() {
        let r = Refusal {
            server: "3.0.0".into(),
            client: "2.1.0".into(),
            upgrade_to: Some("3.0.0".into()),
            index_error: None,
        };
        let s = r.to_string();
        let up = s.find("carbon upgrade --to 3.0.0").expect(&s);
        let ign = s.find("--ignore-version").expect(&s);
        assert!(up < ign, "{s}");
        assert!(s.contains("own risk"), "{s}");
        assert_eq!(
            r.fields(),
            json!({"code": "api_major_mismatch", "server": "3.0.0", "client": "2.1.0", "upgrade_to": "3.0.0", "command": "carbon upgrade --to 3.0.0"})
        );
        let none = Refusal {
            upgrade_to: None,
            ..r
        };
        assert!(
            none.to_string()
                .contains("No carbon release speaks Carbon MCP API 3.x")
        );
        assert_eq!(none.fields()["upgrade_to"], Value::Null);
        assert_eq!(none.fields()["command"], Value::Null);
    }

    #[test]
    fn replace_swaps_the_file_whole() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("carbon");
        std::fs::write(&p, b"old").unwrap();
        replace(&p, b"new").unwrap();
        assert_eq!(std::fs::read(&p).unwrap(), b"new");
        let left: Vec<_> = std::fs::read_dir(d.path())
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|n| n.contains(".upgrade-"))
            .collect();
        assert!(left.is_empty(), "{left:?}");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = std::fs::metadata(&p).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o755);
        }
    }
}
