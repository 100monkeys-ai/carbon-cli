//! What carbon keeps between runs so that a call is one request (zaru
//! ITEM-1787): the MCP session a token opened, and the tool list that session
//! was shown.
//!
//! One small file per token, in `<cache dir>/carbon/sessions`: its name is a
//! digest of the server, the caller (the profile and its session), the token
//! and this carbon's version, so another token, profile or session never
//! finds it. The token itself is in no name and no file. The tool lists are
//! kept beside it under their own SHA-256, one copy for all the sessions
//! that were shown the same list.
//!
//! Everything here is a cache: a file that is missing, damaged or cannot be
//! written only costs the requests it would have saved.

use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest as _, Sha256};

use crate::auth::Token;

/// Names the cache directory in place of the platform's.
pub const CACHE_ENV: &str = "CARBON_CACHE_DIR";

/// How long a kept tool list is used before the server is asked again. A
/// server says when a tool's schema is not the one the session was shown
/// (`schema_changed`, Carbon Forge ADR-0241 D4); this bounds what a server
/// that does not say so could hide.
pub const TOOLS_FRESH_SECS: i64 = 900;

/// A file no run has written for this long is removed.
const UNUSED: Duration = Duration::from_secs(24 * 60 * 60);

/// `$CARBON_CACHE_DIR`, else `<cache dir>/carbon`.
pub fn cache_dir() -> Option<PathBuf> {
    match std::env::var(CACHE_ENV) {
        Ok(p) if !p.is_empty() => Some(PathBuf::from(p)),
        _ => dirs::cache_dir().map(|d| d.join("carbon")),
    }
}

/// A session a token opened, and the list it was shown.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Kept {
    /// The `Mcp-Session-Id` the server answered.
    pub session: String,
    /// The MCP protocol revision the server answered.
    pub protocol: Option<String>,
    /// The Carbon MCP API version the server advertised.
    pub api: Option<String>,
    /// The SHA-256 of the tool list the session was last shown.
    pub tools: Option<String>,
    /// When it was shown (Unix seconds).
    pub listed_at: i64,
}

fn sha256_hex(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

/// The files of one token.
#[derive(Debug, Clone)]
pub struct Store {
    dir: PathBuf,
    name: String,
}

impl Store {
    /// The store in `dir` of `token` as `caller` presents it to `endpoint`.
    pub fn new(dir: &Path, endpoint: &str, caller: &str, token: &Token) -> Self {
        let key = [
            env!("CARGO_PKG_VERSION"),
            endpoint.trim_end_matches('/'),
            caller,
            token.expose(),
        ]
        .join("\n");
        Self {
            dir: dir.join("sessions"),
            name: format!("{}.json", &sha256_hex(key.as_bytes())[..32]),
        }
    }

    pub fn load(&self) -> Option<Kept> {
        serde_json::from_slice(&std::fs::read(self.dir.join(&self.name)).ok()?).ok()
    }

    /// The tool list kept under `sha256`, if its bytes still are that list.
    pub fn load_tools(&self, sha256: &str) -> Option<Vec<Value>> {
        let bytes = std::fs::read(self.dir.join(tools_name(sha256))).ok()?;
        if sha256_hex(&bytes) != sha256 {
            return None;
        }
        serde_json::from_slice(&bytes).ok()
    }

    pub fn save(&self, kept: &Kept) {
        if let Ok(bytes) = serde_json::to_vec(kept) {
            if self.write(&self.name, &bytes) {
                self.prune();
            }
        }
    }

    /// Keep a tool list; answers its SHA-256, or None when it is not kept.
    pub fn save_tools(&self, tools: &[Value]) -> Option<String> {
        let bytes = serde_json::to_vec(tools).ok()?;
        let sha256 = sha256_hex(&bytes);
        self.write(&tools_name(&sha256), &bytes).then_some(sha256)
    }

    pub fn forget(&self) {
        let _ = std::fs::remove_file(self.dir.join(&self.name));
    }

    /// Whether the directory is there and is this user's own: a real one, not
    /// a link, that no one else can enter.
    fn private_dir(&self) -> bool {
        std::fs::create_dir_all(&self.dir).is_ok()
            && std::fs::symlink_metadata(&self.dir).is_ok_and(|m| m.is_dir())
            && only_for_this_user(&self.dir)
    }

    /// Write a file whole, readable by this user only: a new temporary file,
    /// then renamed over it. Answers whether it is there.
    fn write(&self, name: &str, bytes: &[u8]) -> bool {
        use std::io::Write as _;
        if !self.private_dir() {
            return false;
        }
        let tmp = self.dir.join(format!(".{name}.{}.tmp", std::process::id()));
        let mut o = std::fs::OpenOptions::new();
        o.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt as _;
            o.mode(0o600);
        }
        let Ok(mut f) = o.open(&tmp) else {
            return false;
        };
        let written = f.write_all(bytes);
        drop(f);
        let written = written.and_then(|()| std::fs::rename(&tmp, self.dir.join(name)));
        if written.is_err() {
            let _ = std::fs::remove_file(&tmp);
        }
        written.is_ok()
    }

    /// Remove the sessions and tool lists no run has written for a day: a
    /// token lives an hour or so, and each one leaves a file. Whatever else
    /// is in the directory stays.
    fn prune(&self) {
        let Ok(entries) = std::fs::read_dir(&self.dir) else {
            return;
        };
        let now = SystemTime::now();
        for entry in entries.flatten() {
            let unused = entry
                .metadata()
                .ok()
                .filter(|m| m.is_file())
                .and_then(|m| m.modified().ok())
                .and_then(|at| now.duration_since(at).ok())
                .is_some_and(|age| age > UNUSED);
            if unused && is_own(&entry.path()) {
                let _ = std::fs::remove_file(entry.path());
            }
        }
    }
}

/// Let no one but this user into `dir`. Answers whether that is so.
#[cfg(unix)]
fn only_for_this_user(dir: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt as _;
    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700)).is_ok()
}

/// Elsewhere the directory keeps the rights of the user's own folder it is in.
#[cfg(not(unix))]
fn only_for_this_user(_dir: &Path) -> bool {
    true
}

/// Whether carbon wrote the file at `path`: its name is a session's or a tool
/// list's, and its content is what carbon writes under that name.
fn is_own(path: &Path) -> bool {
    let Some(name) = path
        .file_name()
        .and_then(|n| n.to_str())
        .and_then(|n| n.strip_suffix(".json"))
    else {
        return false;
    };
    let is_digest = |text: &str, len: usize| {
        text.len() == len && text.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
    };
    let list = name.strip_prefix("tools-");
    if !list.map_or_else(|| is_digest(name, 32), |sha256| is_digest(sha256, 64)) {
        return false;
    }
    let Ok(bytes) = std::fs::read(path) else {
        return false;
    };
    match list {
        Some(sha256) => sha256_hex(&bytes) == sha256,
        None => serde_json::from_slice::<Kept>(&bytes)
            .and_then(|kept| serde_json::to_vec(&kept))
            .is_ok_and(|written| written == bytes),
    }
}

fn tools_name(sha256: &str) -> String {
    format!("tools-{sha256}.json")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn kept() -> Kept {
        Kept {
            session: "s-1".into(),
            protocol: Some("2025-06-18".into()),
            api: Some("4.1.0".into()),
            tools: None,
            listed_at: 0,
        }
    }

    fn store(dir: &Path, server: &str, caller: &str, token: &str) -> Store {
        Store::new(dir, server, caller, &Token::new(token).unwrap())
    }

    #[test]
    fn a_session_is_found_only_by_the_token_caller_and_server_that_opened_it() {
        let tmp = tempfile::tempdir().unwrap();
        let d = tmp.path();
        store(d, "https://a/api/mcp", "worker/one", "tok-1").save(&kept());
        assert_eq!(
            store(d, "https://a/api/mcp/", "worker/one", "tok-1").load(),
            Some(kept())
        );
        for (server, caller, token) in [
            ("https://a/api/mcp", "worker/one", "tok-2"),
            ("https://a/api/mcp", "worker/two", "tok-1"),
            ("https://a/api/mcp", "other", "tok-1"),
            ("https://b/api/mcp", "worker/one", "tok-1"),
        ] {
            assert_eq!(store(d, server, caller, token).load(), None);
        }
    }

    #[test]
    fn a_tool_list_is_kept_under_its_own_hash_and_a_damaged_one_is_not_read() {
        let tmp = tempfile::tempdir().unwrap();
        let s = store(tmp.path(), "https://a/api/mcp", "w", "tok-1");
        let list = vec![json!({"name": "trees.get"})];
        let sha = s.save_tools(&list).unwrap();
        assert_eq!(s.load_tools(&sha), Some(list));
        std::fs::write(tmp.path().join("sessions").join(tools_name(&sha)), b"[]").unwrap();
        assert_eq!(s.load_tools(&sha), None);
    }

    /// zaru ITEM-2267: after a day the clean-up takes the files carbon wrote,
    /// told by name and content, and leaves all else in the directory.
    #[cfg(unix)]
    #[test]
    fn the_clean_up_takes_only_what_carbon_wrote() {
        let tmp = tempfile::tempdir().unwrap();
        let s = store(tmp.path(), "https://a/api/mcp", "w", "tok-1");
        let ended = store(tmp.path(), "https://a/api/mcp", "w", "tok-0");
        ended.save(&kept());
        let list = [json!({"name": "trees.get"})];
        let tools = tools_name(&ended.save_tools(&list).unwrap());

        let hex = "0123456789abcdef".repeat(4);
        let foreign = [
            "notes.txt".to_string(),
            "notes.json".to_string(),
            format!("{}.json", &hex[..32]),
            tools_name(&hex),
            format!(".{}.1.tmp", ended.name),
        ];
        let theirs = r#"{"session":"mine","listed_at":0,"more":1}"#;
        for name in &foreign {
            std::fs::write(s.dir.join(name), theirs).unwrap();
        }
        std::fs::create_dir(s.dir.join("folder")).unwrap();
        let linked = tmp.path().join("linked");
        std::fs::write(&linked, "as it was").unwrap();
        std::os::unix::fs::symlink(&linked, s.dir.join("link")).unwrap();

        let days_ago = SystemTime::now() - 2 * UNUSED;
        let mut all: Vec<&str> = foreign.iter().map(String::as_str).collect();
        all.extend([ended.name.as_str(), tools.as_str(), "folder", "link"]);
        for name in &all {
            let f = std::fs::File::open(s.dir.join(name)).unwrap();
            f.set_modified(days_ago).unwrap();
        }

        s.save(&kept());

        assert_eq!(s.load(), Some(kept()));
        for name in &all {
            let there = std::fs::symlink_metadata(s.dir.join(name)).is_ok();
            let own = [ended.name.as_str(), tools.as_str()].contains(name);
            assert_eq!(there, !own, "{name}");
        }
        assert_eq!(std::fs::read_to_string(&linked).unwrap(), "as it was");
    }

    /// zaru ITEM-2267: only a real directory of this user's is used, so a
    /// link in its place, and what it leads to, stay as they are.
    #[cfg(unix)]
    #[test]
    fn a_link_in_place_of_the_directory_is_not_used() {
        use std::os::unix::fs::PermissionsExt as _;
        let tmp = tempfile::tempdir().unwrap();
        let other = tmp.path().join("other");
        std::fs::create_dir(&other).unwrap();
        std::fs::set_permissions(&other, std::fs::Permissions::from_mode(0o755)).unwrap();
        std::os::unix::fs::symlink(&other, tmp.path().join("sessions")).unwrap();
        let s = store(tmp.path(), "https://a/api/mcp", "w", "tok-1");
        s.save(&kept());
        assert_eq!(s.save_tools(&[json!({"name": "trees.get"})]), None);
        assert_eq!(s.load(), None);
        assert_eq!(std::fs::read_dir(&other).unwrap().count(), 0);
        let mode = std::fs::metadata(&other).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o755);
    }

    #[cfg(unix)]
    #[test]
    fn a_link_in_place_of_the_temporary_file_is_not_written_through() {
        let tmp = tempfile::tempdir().unwrap();
        let other = tmp.path().join("other");
        std::fs::write(&other, "as it was").unwrap();
        let s = store(tmp.path(), "https://a/api/mcp", "w", "tok-1");
        std::fs::create_dir(&s.dir).unwrap();
        let name = format!(".{}.{}.tmp", s.name, std::process::id());
        std::os::unix::fs::symlink(&other, s.dir.join(name)).unwrap();
        s.save(&kept());
        assert_eq!(std::fs::read_to_string(&other).unwrap(), "as it was");
        assert_eq!(s.load(), None);
    }

    #[cfg(unix)]
    #[test]
    fn the_files_are_private_and_hold_no_token() {
        use std::os::unix::fs::PermissionsExt as _;
        let tmp = tempfile::tempdir().unwrap();
        store(tmp.path(), "https://a/api/mcp", "w", "tok-secret").save(&kept());
        let dir = tmp.path().join("sessions");
        let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&dir), 0o700);
        let files: Vec<PathBuf> = std::fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().path())
            .collect();
        assert_eq!(files.len(), 1);
        assert_eq!(mode(&files[0]), 0o600);
        assert!(!files[0].to_string_lossy().contains("tok-secret"));
        assert!(
            !std::fs::read_to_string(&files[0])
                .unwrap()
                .contains("tok-secret")
        );
    }
}
