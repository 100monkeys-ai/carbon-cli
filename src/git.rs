//! Git object ids, as the Carbon SCM specification's chapter 7 (`git-archive`)
//! renders them: SHA-1 blobs, nested trees from a manifest, and the commit
//! whose `Carbon-*` trailers bind a rendered phenotype to the record.

use std::collections::BTreeMap;

use serde::Serialize;
use sha1::{Digest, Sha1};

/// Git's empty tree.
pub const EMPTY_TREE: &str = "4b825dc642cb6eb9a060e54bf8d69288fbee4904";

/// The trailers every rendered commit carries (R7.6, R7.9).
pub const COMMIT_TRAILERS: [&str; 4] = [
    "Carbon-Changeset",
    "Carbon-Tree-Revision",
    "Carbon-Seal",
    "Carbon-Manifest",
];

fn raw_object_id(kind: &str, body: &[u8]) -> [u8; 20] {
    let mut h = Sha1::new();
    h.update(format!("{kind} {}\0", body.len()).as_bytes());
    h.update(body);
    h.finalize().into()
}

/// R7.1: SHA-1 of `<type> <length>\0<body>`, as 40 lowercase hex.
pub fn object_id(kind: &str, body: &[u8]) -> String {
    hex::encode(raw_object_id(kind, body))
}

/// R7.2: a blob's git id.
pub fn blob_id(bytes: &[u8]) -> String {
    object_id("blob", bytes)
}

/// One entry of a tree to render: its path, mode and git id (a blob id, or a
/// submodule link's commit).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitEntry {
    pub path: String,
    pub mode: String,
    pub id: String,
}

enum Node {
    Leaf { mode: String, id: [u8; 20] },
    Dir(BTreeMap<String, Node>),
}

/// R7.3: the root tree id of a manifest's entries, nested by `/`.
pub fn tree_id(entries: &[GitEntry]) -> Result<String, String> {
    let mut root: BTreeMap<String, Node> = BTreeMap::new();
    for e in entries {
        insert(&mut root, e)?;
    }
    Ok(hex::encode(write_tree(&root)))
}

fn insert(root: &mut BTreeMap<String, Node>, e: &GitEntry) -> Result<(), String> {
    let id = decode_id(e)?;
    let parts: Vec<&str> = e.path.split('/').collect();
    let mut cur = root;
    for (i, part) in parts.iter().enumerate() {
        if part.is_empty() {
            return Err(format!("The path {} has an empty segment.", e.path));
        }
        if i + 1 == parts.len() {
            if cur.contains_key(*part) {
                return Err(format!("The path {} occurs twice.", e.path));
            }
            cur.insert(
                (*part).to_string(),
                Node::Leaf {
                    mode: e.mode.clone(),
                    id,
                },
            );
        } else {
            let node = cur
                .entry((*part).to_string())
                .or_insert_with(|| Node::Dir(BTreeMap::new()));
            cur = match node {
                Node::Dir(children) => children,
                Node::Leaf { .. } => {
                    return Err(format!("The entry at {} is inside a file.", e.path));
                }
            };
        }
    }
    Ok(())
}

fn decode_id(e: &GitEntry) -> Result<[u8; 20], String> {
    if e.mode == "160000" && e.id.len() == 64 {
        return Err(format!(
            "The submodule link at {} names a 64-hex (SHA-256) commit, which a SHA-1 git repository cannot hold.",
            e.path
        ));
    }
    let bytes =
        hex::decode(&e.id).map_err(|_| format!("The entry at {} names no 40-hex id.", e.path))?;
    bytes
        .try_into()
        .map_err(|_| format!("The entry at {} names no 40-hex id.", e.path))
}

fn write_tree(children: &BTreeMap<String, Node>) -> [u8; 20] {
    let mut items: Vec<(Vec<u8>, &str, String, [u8; 20])> = children
        .iter()
        .map(|(name, node)| match node {
            Node::Leaf { mode, id } => (name.as_bytes().to_vec(), name.as_str(), mode.clone(), *id),
            Node::Dir(c) => {
                let mut key = name.as_bytes().to_vec();
                key.push(b'/');
                (key, name.as_str(), "40000".to_string(), write_tree(c))
            }
        })
        .collect();
    items.sort_by(|a, b| a.0.cmp(&b.0));
    let mut body = Vec::new();
    for (_, name, mode, id) in items {
        body.extend_from_slice(mode.as_bytes());
        body.push(b' ');
        body.extend_from_slice(name.as_bytes());
        body.push(0);
        body.extend_from_slice(&id);
    }
    raw_object_id("tree", &body)
}

/// A commit object's headers, message and trailers.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct CommitInfo {
    pub tree: Option<String>,
    pub parents: Vec<String>,
    pub author: Option<String>,
    pub committer: Option<String>,
    pub message: String,
    pub trailers: Vec<(String, String)>,
}

impl CommitInfo {
    /// The value of the first trailer with this key.
    pub fn trailer(&self, key: &str) -> Option<&str> {
        self.trailers
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.as_str())
    }
}

/// Parse a raw commit object body (`git cat-file commit <id>`).
pub fn parse_commit(body: &str) -> Result<CommitInfo, String> {
    let (head, message) = body
        .split_once("\n\n")
        .ok_or("the commit has no blank line after its headers")?;
    let mut info = CommitInfo {
        message: message.to_string(),
        ..CommitInfo::default()
    };
    for line in head.lines() {
        if let Some(v) = line.strip_prefix("tree ") {
            info.tree = Some(v.trim().to_string());
        } else if let Some(v) = line.strip_prefix("parent ") {
            info.parents.push(v.trim().to_string());
        } else if let Some(v) = line.strip_prefix("author ") {
            info.author = Some(v.to_string());
        } else if let Some(v) = line.strip_prefix("committer ") {
            info.committer = Some(v.to_string());
        }
    }
    if info.tree.is_none() {
        return Err("the commit names no tree".to_string());
    }
    let last = message
        .trim_end_matches('\n')
        .rsplit("\n\n")
        .next()
        .unwrap_or("");
    let mut trailers = Vec::new();
    for line in last.lines() {
        match line.split_once(": ") {
            Some((k, v))
                if !k.is_empty() && k.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') =>
            {
                trailers.push((k.to_string(), v.to_string()));
            }
            _ => {
                trailers.clear();
                break;
            }
        }
    }
    info.trailers = trailers;
    Ok(info)
}

#[cfg(test)]
mod tests {
    use super::*;

    const HELLO: &str = "ce013625030ba8dba906f756967f9e9ca394464a";

    fn e(path: &str, mode: &str, id: &str) -> GitEntry {
        GitEntry {
            path: path.into(),
            mode: mode.into(),
            id: id.into(),
        }
    }

    #[test]
    fn blob_vectors() {
        assert_eq!(blob_id(b"hello\n"), HELLO);
        assert_eq!(blob_id(b""), "e69de29bb2d1d6434b8b29ae775ad8c2e48c5391");
        assert_eq!(
            blob_id(b"README.md"),
            "42061c01a1c70097d1e4579f29a5adf40abdec95"
        );
    }

    #[test]
    fn nested_tree_vector() {
        let entries = vec![
            e("a.b", "100644", HELLO),
            e("a0", "100644", HELLO),
            e("a-b", "100644", HELLO),
            e("B", "100755", HELLO),
            e("a/x", "100644", HELLO),
        ];
        assert_eq!(
            tree_id(&entries).unwrap(),
            "4a98e4db8cbf031beb4efa03f2a1bf3daa7a0f99"
        );
        assert_eq!(
            tree_id(&[e("x", "100644", HELLO)]).unwrap(),
            "e31a96220fbfbe7601ecc086a36b96dc27a8867e"
        );
    }

    #[test]
    fn empty_tree_vector() {
        assert_eq!(tree_id(&[]).unwrap(), EMPTY_TREE);
    }

    #[test]
    fn symlink_and_submodule_vector() {
        let entries = vec![
            e("README.md", "100644", HELLO),
            e("link", "120000", "42061c01a1c70097d1e4579f29a5adf40abdec95"),
            e("sub", "160000", "0123456789abcdef0123456789abcdef01234567"),
        ];
        assert_eq!(
            tree_id(&entries).unwrap(),
            "b4e55ad69b29e87894fde11a61afb83cd591d576"
        );
    }

    #[test]
    fn refuses_what_a_sha1_archive_cannot_hold() {
        let long = "ab".repeat(32);
        assert!(
            tree_id(&[e("sub", "160000", &long)])
                .unwrap_err()
                .contains("64-hex")
        );
        let twice = vec![e("a", "100644", HELLO), e("a", "100644", HELLO)];
        assert!(tree_id(&twice).unwrap_err().contains("occurs twice"));
        let inside = vec![e("a", "100644", HELLO), e("a/b", "100644", HELLO)];
        assert!(tree_id(&inside).unwrap_err().contains("inside a file"));
    }

    fn commit_body(parent: Option<&str>, seal: &str) -> String {
        let mut s = String::from("tree 4a98e4db8cbf031beb4efa03f2a1bf3daa7a0f99\n");
        if let Some(p) = parent {
            s.push_str(&format!("parent {p}\n"));
        }
        s.push_str("author 11111111-1111-4111-8111-111111111111 <11111111-1111-4111-8111-111111111111@users.noreply.cortex.page> 1792196970 +0000\n");
        s.push_str(
            "committer Carbon Forge <archive@users.noreply.cortex.page> 1792196970 +0000\n\n",
        );
        s.push_str("pilot: import the tree\n\n");
        s.push_str("Carbon-Changeset: cccccccc-cccc-4ccc-8ccc-cccccccccccc\n");
        s.push_str("Carbon-Tree-Revision: 42\n");
        s.push_str(&format!("Carbon-Seal: {seal}\n"));
        s.push_str(&format!("Carbon-Manifest: {}\n", "5f".repeat(32)));
        s
    }

    #[test]
    fn commit_vectors() {
        let seal = "ab".repeat(32);
        assert_eq!(
            object_id("commit", commit_body(None, &seal).as_bytes()),
            "cfbef873967e8f3c98bf931f862d05bcdff33c54"
        );
        assert_eq!(
            object_id(
                "commit",
                commit_body(Some("d97cd712305b67c8fec61e163bdd75936d58f243"), &seal).as_bytes()
            ),
            "ab767e073cae748f0686210101be0674059832bc"
        );
        assert_eq!(
            object_id("commit", commit_body(None, "unsealed").as_bytes()),
            "0bacc07f86915330fddc3ff20a4be0c8c4c43cf1"
        );
    }

    #[test]
    fn tag_vector() {
        let body = format!(
            "object cfbef873967e8f3c98bf931f862d05bcdff33c54\ntype commit\ntag nn/v1\ntagger 22222222-2222-4222-8222-222222222222 <22222222-2222-4222-8222-222222222222@users.noreply.cortex.page> 1792197000 +0000\n\nCut v1\n\nCarbon-Snapshot: 33333333-3333-4333-8333-333333333333\nCarbon-Snapshot-Seal: {}\n",
            "cd".repeat(32)
        );
        assert_eq!(
            object_id("tag", body.as_bytes()),
            "4d2aeb6e579c75cdd4315fe54540fd68975dc7ea"
        );
    }

    #[test]
    fn parses_commit_trailers() {
        let info = parse_commit(&commit_body(Some("d97c"), "unsealed")).unwrap();
        assert_eq!(
            info.tree.as_deref(),
            Some("4a98e4db8cbf031beb4efa03f2a1bf3daa7a0f99")
        );
        assert_eq!(info.parents, vec!["d97c".to_string()]);
        assert_eq!(info.trailer("Carbon-Tree-Revision"), Some("42"));
        assert_eq!(info.trailer("Carbon-Seal"), Some("unsealed"));
        assert_eq!(info.trailers.len(), 4);
    }

    #[test]
    fn a_message_without_trailers_has_none() {
        let info = parse_commit("tree abc\n\njust a message\n").unwrap();
        assert!(info.trailers.is_empty());
    }
}
