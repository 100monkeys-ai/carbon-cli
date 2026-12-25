//! Content addressing and the seal, as the Carbon SCM specification's chapter 2
//! (`spec` workspace, `carbon-scm/content-addressing-and-seal`) fixes them:
//! canonical JSON, the blob hash, the manifest hash, and the revision,
//! changeset and snapshot seals with their optional Ed25519 signatures.
//! Every vector of that chapter runs in this module's tests.

use std::cmp::Ordering;
use std::fmt::Write as _;

use base64::Engine as _;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Number, Value};
use sha2::{Digest, Sha256};

/// SHA-256 as 64 lowercase hex.
pub fn sha256_hex(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

/// R2.4: a blob's name is the SHA-256 of its exact bytes.
pub fn blob_hash(bytes: &[u8]) -> String {
    sha256_hex(bytes)
}

/// R2.5: a digest given by a caller, in either case, normalised to lowercase.
pub fn normalize_digest(value: &str, field: &str) -> Result<String, String> {
    if value.len() == 64 && value.bytes().all(|b| b.is_ascii_hexdigit()) {
        Ok(value.to_ascii_lowercase())
    } else {
        Err(format!("{field} must be 64 hexadecimal characters."))
    }
}

// ---------------------------------------------------------------- 2.1 CJ

/// R2.1: canonical JSON. Object keys sorted by UTF-16 code units, no
/// whitespace, scalars as ECMAScript `JSON.stringify` writes them.
pub fn canonical_json(v: &Value) -> String {
    let mut out = String::new();
    write_cj(v, &mut out);
    out
}

fn write_cj(v: &Value, out: &mut String) {
    match v {
        Value::Null => out.push_str("null"),
        Value::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        Value::Number(n) => out.push_str(&js_number(n)),
        Value::String(s) => write_js_string(s, out),
        Value::Array(items) => {
            out.push('[');
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                write_cj(item, out);
            }
            out.push(']');
        }
        Value::Object(map) => {
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort_by(|a, b| utf16_cmp(a, b));
            out.push('{');
            for (i, k) in keys.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                write_js_string(k, out);
                out.push(':');
                write_cj(&map[k.as_str()], out);
            }
            out.push('}');
        }
    }
}

/// Compare strings by UTF-16 code units, as ECMAScript's default sort does.
pub fn utf16_cmp(a: &str, b: &str) -> Ordering {
    a.encode_utf16().cmp(b.encode_utf16())
}

/// A string as `JSON.stringify` writes it.
pub fn write_js_string(s: &str, out: &mut String) {
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\u{8}' => out.push_str("\\b"),
            '\u{c}' => out.push_str("\\f"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

/// A number as `JSON.stringify` writes it.
pub fn js_number(n: &Number) -> String {
    if let Some(i) = n.as_i64() {
        return i.to_string();
    }
    if let Some(u) = n.as_u64() {
        return u.to_string();
    }
    js_f64(n.as_f64().unwrap_or(f64::NAN))
}

/// ECMAScript Number::toString for a finite double (NaN and infinities are
/// `null`, as `JSON.stringify` writes them).
pub fn js_f64(x: f64) -> String {
    if !x.is_finite() {
        return "null".to_string();
    }
    if x == 0.0 {
        return "0".to_string();
    }
    let sign = if x < 0.0 { "-" } else { "" };
    // Rust's `{:e}` gives the shortest round-tripping digits.
    let sci = format!("{:e}", x.abs());
    let (mantissa, exp) = sci.split_once('e').unwrap_or((sci.as_str(), "0"));
    let exp: i32 = exp.parse().unwrap_or(0);
    let digits: String = mantissa.chars().filter(|c| *c != '.').collect();
    let k = digits.len() as i32;
    let n = exp + 1;
    let body = if k <= n && n <= 21 {
        format!("{digits}{}", "0".repeat((n - k) as usize))
    } else if 0 < n && n <= 21 {
        format!("{}.{}", &digits[..n as usize], &digits[n as usize..])
    } else if -6 < n && n <= 0 {
        format!("0.{}{digits}", "0".repeat((-n) as usize))
    } else {
        let e = n - 1;
        let es = if e >= 0 {
            format!("+{e}")
        } else {
            e.to_string()
        };
        if k == 1 {
            format!("{digits}e{es}")
        } else {
            format!("{}.{}e{es}", &digits[..1], &digits[1..])
        }
    };
    format!("{sign}{body}")
}

/// R2.2: SHA-256 of the UTF-8 bytes of `CJ(v)`.
pub fn cj_hash(v: &Value) -> String {
    sha256_hex(canonical_json(v).as_bytes())
}

/// R2.3 `sealJsonHash`: a JSON round trip (dropping nothing a parsed value
/// holds), then the canonical JSON digest.
pub fn seal_json_hash(v: &Value) -> String {
    cj_hash(v)
}

// ---------------------------------------------------------- 2.3 manifest

/// One manifest entry (2.3.1).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManifestEntry {
    pub path: String,
    pub mode: String,
    #[serde(default)]
    pub size: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commit: Option<String>,
    #[serde(default, rename = "ref", skip_serializing_if = "Option::is_none")]
    pub reference: Option<String>,
}

impl ManifestEntry {
    pub fn file(path: &str, mode: &str, sha256: &str, size: u64) -> Self {
        Self {
            path: path.to_string(),
            mode: mode.to_string(),
            size,
            sha256: Some(sha256.to_string()),
            commit: None,
            reference: None,
        }
    }

    pub fn submodule(path: &str, commit: &str, reference: Option<&str>) -> Self {
        Self {
            path: path.to_string(),
            mode: "160000".to_string(),
            size: 0,
            sha256: None,
            commit: Some(commit.to_string()),
            reference: reference.map(str::to_owned),
        }
    }

    /// R2.8: the entry line (without its terminating LF).
    pub fn line(&self) -> Result<String, String> {
        match self.mode.as_str() {
            "100644" | "100755" | "120000" => {
                let sha = self
                    .sha256
                    .as_deref()
                    .ok_or_else(|| format!("the entry at {} carries no sha256", self.path))?;
                let sha = normalize_digest(sha, "sha256")?;
                Ok(format!(
                    "{} {} {}\t{}",
                    self.mode, sha, self.size, self.path
                ))
            }
            "160000" => {
                let commit = self
                    .commit
                    .as_deref()
                    .ok_or_else(|| {
                        format!("the submodule link at {} carries no commit", self.path)
                    })?
                    .to_ascii_lowercase();
                Ok(match &self.reference {
                    Some(r) => format!("160000 {commit} 0 {r}\t{}", self.path),
                    None => format!("160000 {commit} 0\t{}", self.path),
                })
            }
            m => Err(format!(
                "the entry at {} has mode {m}, which a manifest cannot hold",
                self.path
            )),
        }
    }
}

/// The canonical text's header line.
pub const MANIFEST_HEADER: &str = "nn-tree-manifest v1\n";

/// R2.7 and R2.8: the canonical manifest text, entries ordered by the bytes
/// of their paths.
pub fn manifest_text(entries: &[ManifestEntry]) -> Result<String, String> {
    let mut sorted: Vec<&ManifestEntry> = entries.iter().collect();
    sorted.sort_by(|a, b| a.path.as_bytes().cmp(b.path.as_bytes()));
    let mut out = MANIFEST_HEADER.to_string();
    for e in sorted {
        out.push_str(&e.line()?);
        out.push('\n');
    }
    Ok(out)
}

/// R2.9: the manifest hash.
pub fn manifest_hash(entries: &[ManifestEntry]) -> Result<String, String> {
    manifest_text(entries).map(|t| sha256_hex(t.as_bytes()))
}

// ------------------------------------------------------------- 2.5 seals

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SealError {
    #[error("the seal fields are not a JSON object")]
    NotObject,
    #[error("the seal version {0} is unknown")]
    UnknownVersion(String),
    #[error("the seal kind {kind} is not defined under {v}")]
    UnknownKind { kind: String, v: String },
    #[error("the seal is missing the field `{0}`")]
    Missing(String),
    #[error("`{field}` is not a seal field of a {kind} under {v}")]
    Extra {
        field: String,
        kind: String,
        v: String,
    },
}

const REVISION_V1: &[&str] = &[
    "v",
    "kind",
    "workspace_id",
    "entity_id",
    "revision_id",
    "parent_revision_id",
    "prev_seal_hash",
    "prev_content_hash",
    "content_hash",
    "metadata_hash",
    "actor",
    "changeset_id",
    "at",
];
const REVISION_V2_EXTRA: &[&str] = &["path", "title"];
const CHANGESET: &[&str] = &[
    "v",
    "kind",
    "workspace_id",
    "changeset_id",
    "actor",
    "intent_hash",
    "entity_count",
    "at",
    "members",
];
const CHANGESET_V2_EXTRA: &[&str] = &["lane"];
const SNAPSHOT: &[&str] = &[
    "v",
    "kind",
    "workspace_id",
    "snapshot_id",
    "manifest_sha256",
    "prev_seal_hash",
    "actor",
    "at",
];

/// R2.11, R2.21, R2.22b, R2.23: the seal bytes of a revision, changeset or snapshot
/// seal, from exactly its fields. A row naming no version is `nn-seal/1`.
/// A changeset's members are ordered per R2.20.
pub fn seal_bytes(fields: &Value) -> Result<String, SealError> {
    let mut obj: Map<String, Value> = fields.as_object().ok_or(SealError::NotObject)?.clone();
    let v = match obj.get("v") {
        None | Some(Value::Null) => {
            obj.insert("v".into(), Value::String("nn-seal/1".into()));
            "nn-seal/1".to_string()
        }
        Some(Value::String(s)) => s.clone(),
        Some(other) => return Err(SealError::UnknownVersion(other.to_string())),
    };
    let kind = obj
        .get("kind")
        .and_then(Value::as_str)
        .ok_or_else(|| SealError::Missing("kind".into()))?
        .to_string();
    let expected: Vec<&str> = match (v.as_str(), kind.as_str()) {
        ("nn-seal/1", "page" | "atom" | "tree" | "library") => REVISION_V1.to_vec(),
        ("nn-seal/2", "page" | "atom" | "tree" | "library") => REVISION_V1
            .iter()
            .chain(REVISION_V2_EXTRA)
            .copied()
            .collect(),
        ("nn-seal/1", "changeset") => CHANGESET.to_vec(),
        // R2.22b: a changeset a lane landed binds the lane's landing event.
        ("nn-seal/2", "changeset") => CHANGESET
            .iter()
            .chain(CHANGESET_V2_EXTRA)
            .copied()
            .collect(),
        ("nn-seal/1", "snapshot") => SNAPSHOT.to_vec(),
        ("nn-seal/1" | "nn-seal/2", _) => return Err(SealError::UnknownKind { kind, v }),
        _ => return Err(SealError::UnknownVersion(v)),
    };
    for f in &expected {
        if !obj.contains_key(*f) {
            return Err(SealError::Missing((*f).to_string()));
        }
    }
    if let Some(extra) = obj.keys().find(|k| !expected.contains(&k.as_str())) {
        return Err(SealError::Extra {
            field: extra.clone(),
            kind,
            v,
        });
    }
    if kind == "changeset" {
        if let Some(Value::Array(members)) = obj.get_mut("members") {
            sort_members(members);
        }
    }
    Ok(canonical_json(&Value::Object(obj)))
}

/// R2.12: the seal hash, SHA-256 over the seal bytes.
pub fn seal_hash(fields: &Value) -> Result<String, SealError> {
    seal_bytes(fields).map(|b| sha256_hex(b.as_bytes()))
}

/// R2.20: members by kind, then entity id (code-unit order), then revision id
/// as a non-negative decimal number.
pub fn sort_members(members: &mut [Value]) {
    fn s<'a>(v: &'a Value, k: &str) -> &'a str {
        v.get(k).and_then(Value::as_str).unwrap_or("")
    }
    fn rev(v: &Value) -> String {
        match v.get("revision_id") {
            Some(Value::String(s)) => s.clone(),
            Some(Value::Number(n)) => n.to_string(),
            _ => String::new(),
        }
    }
    members.sort_by(|a, b| {
        utf16_cmp(s(a, "kind"), s(b, "kind"))
            .then_with(|| utf16_cmp(s(a, "entity_id"), s(b, "entity_id")))
            .then_with(|| {
                let (ra, rb) = (rev(a), rev(b));
                ra.len().cmp(&rb.len()).then_with(|| ra.cmp(&rb))
            })
    });
}

/// R2.18: a key id is the first 16 hex of the SHA-256 of the raw public key.
pub fn key_id(public_key: &[u8; 32]) -> String {
    sha256_hex(public_key)[..16].to_string()
}

/// Decode `N` bytes given as hex or base64 (standard or URL-safe).
pub fn decode_bytes<const N: usize>(s: &str, what: &str) -> Result<[u8; N], String> {
    let s = s.trim();
    let raw = if s.len() == 2 * N && s.bytes().all(|b| b.is_ascii_hexdigit()) {
        hex::decode(s).map_err(|e| format!("{what}: {e}"))?
    } else {
        let engines = [
            base64::engine::general_purpose::STANDARD,
            base64::engine::general_purpose::STANDARD_NO_PAD,
            base64::engine::general_purpose::URL_SAFE,
            base64::engine::general_purpose::URL_SAFE_NO_PAD,
        ];
        engines
            .iter()
            .find_map(|e| e.decode(s).ok())
            .ok_or_else(|| format!("{what} is neither {} hex characters nor base64", 2 * N))?
    };
    raw.try_into()
        .map_err(|v: Vec<u8>| format!("{what} is {} bytes, not {N}", v.len()))
}

/// R2.12: verify a pure Ed25519 (RFC 8032) signature over the seal bytes.
pub fn verify_signature(
    message: &[u8],
    signature: &[u8; 64],
    public_key: &[u8; 32],
) -> Result<(), String> {
    use ed25519_dalek::Verifier as _;
    let key = ed25519_dalek::VerifyingKey::from_bytes(public_key)
        .map_err(|_| "the public key is not a valid Ed25519 key".to_string())?;
    let sig = ed25519_dalek::Signature::from_bytes(signature);
    key.verify(message, &sig)
        .map_err(|_| "the signature does not verify".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const WS: &str = "11111111-1111-4111-8111-111111111111";
    const PAGE: &str = "22222222-2222-4222-8222-222222222222";
    const USER: &str = "33333333-3333-4333-8333-333333333333";

    fn rep(s: &str, n: usize) -> String {
        s.repeat(n)
    }

    #[test]
    fn blob_vectors() {
        assert_eq!(
            blob_hash(b"hello\n"),
            "5891b5b522d5df086d0ff0b110fbd9d21bb4fc7163af34d08286a2e846f6be03"
        );
        assert_eq!(
            blob_hash(b"README.md"),
            "b335630551682c19a781afebcf4d07bf978fb1f8ac04c6bf87428ed5106870f5"
        );
        assert_eq!(
            blob_hash(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
    }

    #[test]
    fn digest_normalisation() {
        assert_eq!(
            normalize_digest(&rep("AB", 32), "sha256").unwrap(),
            rep("ab", 32)
        );
        assert_eq!(
            normalize_digest("xyz", "sha256").unwrap_err(),
            "sha256 must be 64 hexadecimal characters."
        );
    }

    #[test]
    fn manifest_vector_files() {
        let a = rep("a", 64);
        let b = rep("b", 64);
        let entries = vec![
            ManifestEntry::file("src/z.ts", "100644", &b, 2),
            ManifestEntry::file("README.md", "100644", &a, 10),
            ManifestEntry::file("bin/run", "100755", &a, 10),
        ];
        let text = manifest_text(&entries).unwrap();
        assert_eq!(
            text,
            format!(
                "nn-tree-manifest v1\n100644 {a} 10\tREADME.md\n100755 {a} 10\tbin/run\n100644 {b} 2\tsrc/z.ts\n"
            )
        );
        assert_eq!(
            manifest_hash(&entries).unwrap(),
            "3c17ace41939ae71d619bf0a044f36188182e0ad98bb495160a04669888ee7cc"
        );
    }

    #[test]
    fn manifest_vector_symlink_and_submodule() {
        let a = rep("a", 64);
        let b = rep("b", 64);
        let commit = "0123456789abcdef0123456789abcdef01234567";
        let entries = vec![
            ManifestEntry::file("README.md", "100644", &a, 10),
            ManifestEntry::file("current", "120000", &b, 7),
            ManifestEntry::submodule("vendor/lib", commit, None),
        ];
        assert_eq!(
            manifest_hash(&entries).unwrap(),
            "191379f520a12a9b05ee054d794259df5b025348ae3fa47f135d3049601dec30"
        );
    }

    #[test]
    fn manifest_vector_submodule_ref() {
        let commit = "0123456789abcdef0123456789abcdef01234567";
        let e = ManifestEntry::submodule(
            "vendor/lib",
            commit,
            Some("tree:acme-lib/src/vendor/lib@v1.2"),
        );
        assert_eq!(
            e.line().unwrap(),
            format!("160000 {commit} 0 tree:acme-lib/src/vendor/lib@v1.2\tvendor/lib")
        );
        assert_eq!(
            manifest_hash(&[e]).unwrap(),
            "8bfd0b38f7a840431bfb557ee7882c524306e9dc9ad3ba3a6879178bcf0b230d"
        );
    }

    #[test]
    fn manifest_vector_empty() {
        assert_eq!(
            manifest_hash(&[]).unwrap(),
            "e41f6e5a56edeee3855deccb33b9a8f257699385b0f6ac05156da66929b5eb59"
        );
    }

    #[test]
    fn manifest_orders_by_bytes_prefix_first() {
        let a = rep("a", 64);
        let entries = vec![
            ManifestEntry::file("ab", "100644", &a, 1),
            ManifestEntry::file("a/b", "100644", &a, 1),
            ManifestEntry::file("a", "100644", &a, 1),
            ManifestEntry::file("B", "100644", &a, 1),
        ];
        let text = manifest_text(&entries).unwrap();
        let paths: Vec<&str> = text
            .lines()
            .skip(1)
            .map(|l| l.split('\t').nth(1).unwrap())
            .collect();
        assert_eq!(paths, vec!["B", "a", "a/b", "ab"]);
    }

    fn page_fields(v: &str) -> Value {
        let mut f = json!({
            "v": v, "kind": "page", "workspace_id": WS, "entity_id": PAGE,
            "revision_id": "42", "parent_revision_id": "41",
            "prev_seal_hash": rep("aa", 32), "prev_content_hash": null,
            "content_hash": rep("bb", 32), "metadata_hash": rep("cc", 32),
            "actor": USER, "changeset_id": null, "at": "1760652000123456"
        });
        if v == "nn-seal/2" {
            f["path"] = json!("notes/plan");
            f["title"] = json!("Plan");
        }
        f
    }

    #[test]
    fn seal_v1_vector() {
        let f = page_fields("nn-seal/1");
        let bytes = seal_bytes(&f).unwrap();
        let expected = format!(
            "{{\"actor\":\"{USER}\",\"at\":\"1760652000123456\",\"changeset_id\":null,\"content_hash\":\"{b}\",\"entity_id\":\"{PAGE}\",\"kind\":\"page\",\"metadata_hash\":\"{c}\",\"parent_revision_id\":\"41\",\"prev_content_hash\":null,\"prev_seal_hash\":\"{a}\",\"revision_id\":\"42\",\"v\":\"nn-seal/1\",\"workspace_id\":\"{WS}\"}}",
            a = rep("aa", 32),
            b = rep("bb", 32),
            c = rep("cc", 32)
        );
        assert_eq!(bytes, expected);
        assert_eq!(
            seal_hash(&f).unwrap(),
            "bc678004cc919699a16ec445cc1095b8a43282ebe7071afe049b156db1111e4e"
        );
    }

    #[test]
    fn seal_without_version_is_v1() {
        let mut f = page_fields("nn-seal/1");
        f.as_object_mut().unwrap().remove("v");
        assert_eq!(
            seal_hash(&f).unwrap(),
            "bc678004cc919699a16ec445cc1095b8a43282ebe7071afe049b156db1111e4e"
        );
    }

    #[test]
    fn seal_v2_vector() {
        assert_eq!(
            seal_hash(&page_fields("nn-seal/2")).unwrap(),
            "9345344ce5dea07c09e5888ef3fa2c532ffbaabf1c9a7518a5dd90c90b71a9da"
        );
    }

    #[test]
    fn seal_v1_refuses_v2_fields() {
        let mut f = page_fields("nn-seal/1");
        f["path"] = json!("notes/plan");
        assert!(matches!(seal_bytes(&f), Err(SealError::Extra { .. })));
    }

    #[test]
    fn seal_tree_form() {
        let f = json!({
            "v": "nn-seal/2", "kind": "tree", "workspace_id": WS,
            "entity_id": "44444444-4444-4444-8444-444444444444",
            "revision_id": "7", "parent_revision_id": "6",
            "prev_seal_hash": rep("aa", 32), "prev_content_hash": null,
            "content_hash": rep("bb", 32), "metadata_hash": rep("cc", 32),
            "actor": USER, "changeset_id": null, "at": "1760652000123456",
            "path": null, "title": null
        });
        let expected = format!(
            "{{\"actor\":\"{USER}\",\"at\":\"1760652000123456\",\"changeset_id\":null,\"content_hash\":\"{b}\",\"entity_id\":\"44444444-4444-4444-8444-444444444444\",\"kind\":\"tree\",\"metadata_hash\":\"{c}\",\"parent_revision_id\":\"6\",\"path\":null,\"prev_content_hash\":null,\"prev_seal_hash\":\"{a}\",\"revision_id\":\"7\",\"title\":null,\"v\":\"nn-seal/2\",\"workspace_id\":\"{WS}\"}}",
            a = rep("aa", 32),
            b = rep("bb", 32),
            c = rep("cc", 32)
        );
        assert_eq!(seal_bytes(&f).unwrap(), expected);
    }

    #[test]
    fn unknown_version_is_reported_as_the_spec_words_it() {
        let f = page_fields("nn-seal/9");
        assert_eq!(
            seal_bytes(&f).unwrap_err().to_string(),
            "the seal version nn-seal/9 is unknown"
        );
    }

    #[test]
    fn changeset_vector_sorts_members() {
        let f = json!({
            "v": "nn-seal/1", "kind": "changeset", "workspace_id": WS,
            "changeset_id": "44444444-4444-4444-8444-444444444444",
            "actor": USER, "intent_hash": rep("cc", 32), "entity_count": 2,
            "at": "1760652000123456",
            "members": [
                {"kind": "page", "entity_id": PAGE, "revision_id": "42", "seal_hash": rep("aa", 32)},
                {"kind": "atom", "entity_id": "55555555-5555-4555-8555-555555555555", "revision_id": "7", "seal_hash": rep("bb", 32)}
            ]
        });
        assert_eq!(
            seal_hash(&f).unwrap(),
            "6f15127ecb0e93310111728408acb3045e52cea35113ae07498464573b527b8d"
        );
    }

    #[test]
    fn a_changeset_a_lane_landed_binds_its_landing_event() {
        // R2.22b. The vector is the server's own (seal.test.ts).
        let mut f = json!({
            "v": "nn-seal/2", "kind": "changeset", "workspace_id": WS,
            "changeset_id": "44444444-4444-4444-8444-444444444444",
            "actor": USER, "intent_hash": rep("cc", 32), "entity_count": 2,
            "at": "1760652000123456",
            "members": [
                {"kind": "page", "entity_id": PAGE, "revision_id": "42", "seal_hash": rep("aa", 32)},
                {"kind": "atom", "entity_id": "55555555-5555-4555-8555-555555555555", "revision_id": "7", "seal_hash": rep("bb", 32)}
            ],
            "lane": {
                "lane_id": "77777777-7777-4777-8777-777777777777",
                "event_seal_hash": rep("bb", 32)
            }
        });
        assert_eq!(
            seal_hash(&f).unwrap(),
            "e96c4cec392108ffb56204fa76a620ce7ab4682aededd6115a6aaba3442b82e5"
        );
        // The version and the landing go together: neither passes without the other.
        f["v"] = json!("nn-seal/1");
        assert!(matches!(seal_bytes(&f), Err(SealError::Extra { .. })));
        f["v"] = json!("nn-seal/2");
        f.as_object_mut().unwrap().remove("lane");
        assert_eq!(seal_bytes(&f), Err(SealError::Missing("lane".into())));
    }

    #[test]
    fn members_sort_revisions_as_numbers() {
        let mut m = vec![
            json!({"kind": "page", "entity_id": PAGE, "revision_id": "10"}),
            json!({"kind": "page", "entity_id": PAGE, "revision_id": "9"}),
        ];
        sort_members(&mut m);
        assert_eq!(m[0]["revision_id"], "9");
    }

    #[test]
    fn snapshot_manifest_digest_vector() {
        let m = json!({"entries": [], "lanes": [], "predecessor": null, "v": "nn-snap/2", "workspace_id": WS});
        assert_eq!(
            cj_hash(&m),
            "86345aff94832ccea6a55f7a2b890fe1ad1c4187a1dac0ad47bc85156d0ee985"
        );
    }

    #[test]
    fn snapshot_seal_vector() {
        let f = json!({
            "actor": USER, "at": "1760652000123456", "kind": "snapshot",
            "manifest_sha256": rep("b", 64), "prev_seal_hash": null,
            "snapshot_id": "44444444-4444-4444-8444-444444444444",
            "v": "nn-seal/1", "workspace_id": WS
        });
        assert_eq!(
            seal_hash(&f).unwrap(),
            "9bf63ab574bcea87baf77e9e8a109c2af7b9b72d46b6c32e9099cfcc43377dfd"
        );
    }

    #[test]
    fn canonical_json_sorts_by_utf16_and_escapes_like_js() {
        let v = json!({"\u{FF61}": 1, "\u{1F600}": 2, "a": "x\u{1}\"\\\n/é"});
        assert_eq!(
            canonical_json(&v),
            "{\"a\":\"x\\u0001\\\"\\\\\\n/é\",\"\u{1F600}\":2,\"\u{FF61}\":1}"
        );
    }

    #[test]
    fn numbers_like_js() {
        assert_eq!(js_f64(1.0), "1");
        assert_eq!(js_f64(0.1), "0.1");
        assert_eq!(js_f64(-2.5), "-2.5");
        assert_eq!(js_f64(1e21), "1e+21");
        assert_eq!(js_f64(1.5e21), "1.5e+21");
        assert_eq!(js_f64(1e-7), "1e-7");
        assert_eq!(js_f64(1.5e-6), "0.0000015");
        assert_eq!(js_f64(123456789012345680000.0), "123456789012345680000");
        assert_eq!(js_f64(-0.0), "0");
        assert_eq!(js_f64(f64::NAN), "null");
    }

    #[test]
    fn signatures_verify_and_tampering_fails() {
        let signing = ed25519_dalek::SigningKey::from_bytes(&[7u8; 32]);
        let public = signing.verifying_key().to_bytes();
        let bytes = seal_bytes(&page_fields("nn-seal/2")).unwrap();
        use ed25519_dalek::Signer as _;
        let sig = signing.sign(bytes.as_bytes()).to_bytes();
        assert!(verify_signature(bytes.as_bytes(), &sig, &public).is_ok());
        let mut tampered = bytes.clone().into_bytes();
        tampered[10] ^= 1;
        assert_eq!(
            verify_signature(&tampered, &sig, &public).unwrap_err(),
            "the signature does not verify"
        );
        assert_eq!(key_id(&public).len(), 16);
        assert_eq!(key_id(&public), sha256_hex(&public)[..16]);
    }

    #[test]
    fn decode_hex_and_base64() {
        let hex64 = rep("ab", 32);
        let a: [u8; 32] = decode_bytes(&hex64, "key").unwrap();
        let b64 = base64::engine::general_purpose::STANDARD.encode(a);
        let b: [u8; 32] = decode_bytes(&b64, "key").unwrap();
        assert_eq!(a, b);
        assert!(decode_bytes::<32>("abcd", "key").is_err());
    }
}
