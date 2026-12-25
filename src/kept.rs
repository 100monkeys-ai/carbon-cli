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
            self.write(&self.name, &bytes);
        }
        self.prune();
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

    /// Write a file whole, readable by this user only: a temporary file,
    /// then renamed over it. Answers whether it is there.
    fn write(&self, name: &str, bytes: &[u8]) -> bool {
        use std::io::Write as _;
        if std::fs::create_dir_all(&self.dir).is_err() {
            return false;
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let _ = std::fs::set_permissions(&self.dir, std::fs::Permissions::from_mode(0o700));
        }
        let tmp = self.dir.join(format!(".{name}.{}.tmp", std::process::id()));
        let mut o = std::fs::OpenOptions::new();
        o.write(true).create(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt as _;
            o.mode(0o600);
        }
        let written = o
            .open(&tmp)
            .and_then(|mut f| f.write_all(bytes))
            .and_then(|()| std::fs::rename(&tmp, self.dir.join(name)));
        if written.is_err() {
            let _ = std::fs::remove_file(&tmp);
        }
        written.is_ok()
    }

    /// Remove what no run has written for a day: a token lives an hour or
    /// so, and each one leaves a file.
    fn prune(&self) {
        let Ok(entries) = std::fs::read_dir(&self.dir) else {
            return;
        };
        let now = SystemTime::now();
        for entry in entries.flatten() {
            let unused = entry
                .metadata()
                .and_then(|m| m.modified())
                .ok()
                .and_then(|at| now.duration_since(at).ok())
                .is_some_and(|age| age > UNUSED);
            if unused {
                let _ = std::fs::remove_file(entry.path());
            }
        }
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
