mod common;

use std::collections::{BTreeSet, HashMap};
use std::path::Path;
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use carbon_cli::auth::Token;
use carbon_cli::materialize::{self, MaterializeError, Options, Request, Selector};
use carbon_cli::mcp::{ClientOptions, McpClient};
use carbon_cli::seal::{self, ManifestEntry};
use carbon_cli::session::Session;
use common::{CARBON_TOOLS, Mock, Reply, TOKEN, serve_blob_into};
use serde_json::{Value, json};
use tokio::sync::Notify;

/// A tree the mock serves through trees.materialize, paged two entries at a time.
struct Fixture {
    files: Vec<(&'static str, &'static str, Vec<u8>)>,
    symlinks: Vec<(&'static str, &'static str)>,
    submodules: Vec<(&'static str, &'static str, Option<&'static str>)>,
    /// Serve these bytes instead of the named ones for a path.
    corrupt: Option<(&'static str, Vec<u8>)>,
    /// Claim this manifest digest instead of the true one.
    wrong_manifest: bool,
    /// Answer the whole lane even when asked through a checkpoint, as a
    /// server from before lane checkpoints does.
    ignore_through: bool,
    /// Answer another composition hash on every page after the first, as a
    /// lane written to while its pages are read is.
    drift_composition: bool,
    /// Another server that holds the files, each at its path.
    files_at: Option<String>,
}

impl Fixture {
    fn standard() -> Self {
        Self {
            files: vec![
                ("README.md", "100644", b"# hello\n".to_vec()),
                ("bin/run", "100755", b"#!/bin/sh\necho run\n".to_vec()),
                ("src/lib.rs", "100644", b"pub fn x() {}\n".to_vec()),
            ],
            symlinks: vec![("current", "README.md")],
            submodules: vec![(
                "vendor/lib",
                "0123456789abcdef0123456789abcdef01234567",
                Some("tree:ws/repos/lib@v1"),
            )],
            corrupt: None,
            wrong_manifest: false,
            ignore_through: false,
            drift_composition: false,
            files_at: None,
        }
    }

    fn entries(&self) -> Vec<ManifestEntry> {
        let mut out = Vec::new();
        for (p, m, b) in &self.files {
            out.push(ManifestEntry::file(
                p,
                m,
                &seal::blob_hash(b),
                b.len() as u64,
            ));
        }
        for (p, t) in &self.symlinks {
            out.push(ManifestEntry::file(
                p,
                "120000",
                &seal::blob_hash(t.as_bytes()),
                t.len() as u64,
            ));
        }
        for (p, c, r) in &self.submodules {
            out.push(ManifestEntry::submodule(p, c, *r));
        }
        out.sort_by(|a, b| a.path.as_bytes().cmp(b.path.as_bytes()));
        out
    }

    async fn serve(self) -> (Mock, String) {
        let entries = self.entries();
        // What lies in the submodule is no part of the tree's own manifest.
        let in_submodule = |path: &str| path.starts_with("vendor/lib/");
        let mut own = self.entries();
        own.retain(|e| !in_submodule(&e.path));
        let manifest = if self.wrong_manifest {
            "f".repeat(64)
        } else {
            seal::manifest_hash(&own).unwrap()
        };
        let fixture = Arc::new(self);
        let m2 = manifest.clone();
        let mock = Mock::builder()
            .tools(CARBON_TOOLS)
            .start(move |base, blobs: Arc<Mutex<HashMap<String, Vec<u8>>>>| {
                let mut wire = Vec::new();
                for e in &entries {
                    let mut v = serde_json::to_value(e).unwrap();
                    if e.mode == "100644" || e.mode == "100755" {
                        let (_, _, bytes) = fixture.files.iter().find(|f| f.0 == e.path).unwrap();
                        let served = match &fixture.corrupt {
                            Some((p, b)) if *p == e.path => b.clone(),
                            _ => bytes.clone(),
                        };
                        v["url"] = json!(serve_blob_into(
                            &blobs,
                            &base,
                            e.sha256.as_ref().unwrap(),
                            &served
                        ));
                        if let Some(server) = &fixture.files_at {
                            v["url"] = json!(format!("{server}/{}", e.path));
                        }
                    } else if e.mode == "120000" {
                        let (_, t) = fixture.symlinks.iter().find(|s| s.0 == e.path).unwrap();
                        v["target"] = json!(t);
                        v["url"] = Value::Null;
                    }
                    if in_submodule(&e.path) {
                        v["within"] = json!("vendor/lib");
                    }
                    wire.push(v);
                }
                let ignore_through = fixture.ignore_through;
                let drift = fixture.drift_composition;
                common::handler(move |name: &str, args: &Value| {
                    assert_eq!(name, "trees.materialize");
                    assert_eq!(args["workspace"], "ws");
                    let offset = args["offset"].as_u64().unwrap_or(0) as usize;
                    let limit = 2usize;
                    let page: Vec<Value> = wire.iter().skip(offset).take(limit).cloned().collect();
                    let next = if offset + limit < wire.len() {
                        json!(offset + limit)
                    } else {
                        Value::Null
                    };
                    let mut reply = json!({
                        "tree_id": "t-1", "path": "repos/x", "manifest_sha256": m2,
                        "entry_count": wire.len(), "entries": page, "next_offset": next,
                        "lane": args.get("lane").cloned(),
                    });
                    if args.get("lane").is_some() {
                        let c = if drift && offset > 0 { "d" } else { "c" };
                        reply["composition_hash"] = json!(c.repeat(64));
                    }
                    if let Some(t) = args.get("through").filter(|_| !ignore_through) {
                        reply["through"] = json!({"name": t, "sequence": 1});
                    }
                    Reply::Json(reply)
                })
            })
            .await;
        (mock, manifest)
    }
}

fn session(mock: &Mock) -> Session {
    let client = McpClient::new(ClientOptions {
        endpoint: mock.url.clone(),
        token: Some(Token::new(TOKEN).unwrap()),
        debug: false,
        ignore_version: false,
    })
    .unwrap();
    Session::new(client, "ws", None)
}

fn request() -> Request {
    let mut r = Request::new("repos/x", Selector::Lane("cli/initial".into()));
    r.page_size = 2;
    r
}

fn listing(root: &Path) -> BTreeSet<String> {
    fn walk(root: &Path, dir: &Path, out: &mut BTreeSet<String>) {
        for e in std::fs::read_dir(dir).unwrap() {
            let e = e.unwrap();
            let rel = e
                .path()
                .strip_prefix(root)
                .unwrap()
                .to_string_lossy()
                .replace('\\', "/");
            let ft = std::fs::symlink_metadata(e.path()).unwrap().file_type();
            if ft.is_dir() {
                out.insert(format!("{rel}/"));
                walk(root, &e.path(), out);
            } else {
                out.insert(rel);
            }
        }
    }
    let mut out = BTreeSet::new();
    walk(root, root, &mut out);
    out
}

#[tokio::test]
async fn writes_a_verified_tree_and_nothing_else() {
    let (mock, manifest) = Fixture::standard().serve().await;
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("build");
    let report = materialize::materialize(&session(&mock), &request(), &dir, &Options::default())
        .await
        .unwrap();
    assert!(report.manifest_verified);
    assert_eq!(report.manifest_sha256, manifest);
    assert_eq!(report.files, 3);
    assert_eq!(report.executables, 1);
    assert_eq!(
        report.skipped.len(),
        1,
        "the submodule is skipped with a note"
    );
    assert!(report.skipped[0].starts_with("vendor/lib"));

    assert_eq!(std::fs::read(dir.join("README.md")).unwrap(), b"# hello\n");
    assert_eq!(
        std::fs::read(dir.join("src/lib.rs")).unwrap(),
        b"pub fn x() {}\n"
    );
    // The tree's entries, and the materialize marker (ADR-0006 D2): what was
    // read, entry by entry, never anything that makes it a checkout.
    let expected: BTreeSet<String> = [
        ".carbon/",
        ".carbon/.gitignore",
        ".carbon/materialized.json",
        "README.md",
        "bin/",
        "bin/run",
        "current",
        "src/",
        "src/lib.rs",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    assert_eq!(listing(&dir), expected);
    let marker: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(dir.join(".carbon/materialized.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(marker["format"], "carbon-materialized/1");
    assert_eq!(marker["lane"], "cli/initial");
    assert_eq!(marker["entries"].as_object().unwrap().len(), 4);
    // A submodule link has no bytes to hash; the marker keeps its commit and
    // reference, so a patch from this copy knows the link was there.
    assert_eq!(
        marker["submodules"],
        json!({"vendor/lib": {
            "commit": "0123456789abcdef0123456789abcdef01234567",
            "ref": "tree:ws/repos/lib@v1"
        }})
    );
    assert_eq!(
        std::fs::read_to_string(dir.join(".carbon/.gitignore")).unwrap(),
        "*\n"
    );
    assert_eq!(
        report
            .marker
            .as_deref()
            .map(|m| m.ends_with("materialized.json")),
        Some(true)
    );
    // Without one, exactly the tree's entries.
    let bare = tmp.path().join("bare");
    let opts = Options {
        marker: false,
        ..Options::default()
    };
    materialize::materialize(&session(&mock), &request(), &bare, &opts)
        .await
        .unwrap();
    assert!(!bare.join(".carbon").exists());
    std::fs::remove_dir_all(&bare).unwrap();
    // Nothing left beside it either.
    assert_eq!(
        listing(tmp.path())
            .iter()
            .filter(|p| !p.starts_with("build"))
            .count(),
        0
    );

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(dir.join("bin/run"))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o755);
        let mode = std::fs::metadata(dir.join("README.md"))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o644);
        assert_eq!(
            std::fs::read_link(dir.join("current")).unwrap(),
            Path::new("README.md")
        );
    }

    // Every page was asked for, with the lane (twice: with and without the marker).
    let calls = mock.tool_calls();
    assert_eq!(calls.len(), 6);
    for (_, args) in &calls {
        assert_eq!(args["lane"], "cli/initial");
    }

    // The report verifies the directory offline.
    let saved = serde_json::to_value(&report).unwrap();
    let verdict = carbon_cli::verify::run(carbon_cli::verify::Inputs {
        dir: Some(&dir),
        manifest_file: Some(saved),
        ..Default::default()
    })
    .unwrap();
    assert_eq!(verdict.valid, Some(true), "{verdict:?}");
}

#[tokio::test]
async fn a_sha_mismatch_fails_and_writes_nothing() {
    let mut f = Fixture::standard();
    f.corrupt = Some(("src/lib.rs", b"pub fn y() {}\n".to_vec()));
    let (mock, _) = f.serve().await;
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("build");
    let err = materialize::materialize(&session(&mock), &request(), &dir, &Options::default())
        .await
        .unwrap_err();
    let m = err
        .downcast_ref::<MaterializeError>()
        .expect("a verification failure");
    assert!(
        matches!(m, MaterializeError::Digest { path, .. } if path == "src/lib.rs"),
        "{m}"
    );
    assert!(!dir.exists(), "nothing is placed when a digest fails");
    assert!(
        listing(tmp.path()).is_empty(),
        "the staging directory is removed"
    );
}

/// Tells when it is dropped.
struct Dropped(Arc<Notify>);

impl Drop for Dropped {
    fn drop(&mut self) {
        self.0.notify_one();
    }
}

/// `src/lib.rs` fails while the file of `README.md` is being made and the
/// server still owes `bin/run`. The failure is told only once that file is
/// made, or it could turn up after the clean-up. For `bin/run` nobody waits.
#[test]
fn a_failed_download_waits_for_a_file_being_made_and_for_no_server() {
    let making = Arc::new(Notify::new());
    let asked = Arc::new(Notify::new());
    let cut_short = Arc::new(Notify::new());
    let gate = Arc::new((Mutex::new(false), Condvar::new()));
    let open = || {
        *gate.0.lock().unwrap() = true;
        gate.1.notify_all();
    };

    // This runtime starts a thread only for work on files, and the first such
    // work is to make README.md. The thread is held before it does that.
    let held = {
        let (making, gate) = (making.clone(), gate.clone());
        let own = std::thread::current().id();
        move || {
            if std::thread::current().id() != own {
                making.notify_one();
                let shut = gate.0.lock().unwrap();
                drop(gate.1.wait_while(shut, |open| !*open).unwrap());
            }
        }
    };
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .on_thread_start(held)
        .build()
        .unwrap();

    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("build");
    let run = async {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mut f = Fixture::standard();
        f.files_at = Some(format!("http://{}", listener.local_addr().unwrap()));
        let owed = {
            let (asked, cut_short) = (asked.clone(), cut_short.clone());
            move || async move {
                let _dropped = Dropped(cut_short);
                asked.notify_one();
                std::future::pending::<&'static str>().await
            }
        };
        let fails = {
            let (asked, making) = (asked.clone(), making.clone());
            move || async move {
                making.notified().await;
                asked.notified().await;
                axum::http::StatusCode::NOT_FOUND
            }
        };
        let app = axum::Router::new()
            .route("/README.md", axum::routing::get(|| async { "# hello\n" }))
            .route("/bin/run", axum::routing::get(owed))
            .route("/src/lib.rs", axum::routing::get(fails));
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

        let (mock, _) = f.serve().await;
        let (session, request, options) = (session(&mock), request(), Options::default());
        let work = materialize::materialize(&session, &request, &dir, &options);
        let mut work = std::pin::pin!(work);
        let early = tokio::select! {
            biased;
            outcome = &mut work => Some(outcome),
            _ = async {
                cut_short.notified().await;
                tokio::time::sleep(Duration::from_millis(100)).await;
            } => None,
        };
        open();
        match early {
            Some(outcome) => (true, outcome),
            None => (false, work.await),
        }
    };
    let ended = runtime.block_on(async {
        let limit = Duration::from_secs(30);
        tokio::time::timeout(limit, run).await
    });
    // Also after a timeout, or the runtime would wait for its thread for ever.
    open();

    let (early, outcome) = ended.expect("materialize ends");
    assert!(!early, "it ended while a file was still being made");
    let error = format!("{:#}", outcome.unwrap_err());
    assert!(error.contains("src/lib.rs"), "the first failure: {error}");
    assert!(listing(tmp.path()).is_empty(), "nothing is left behind");
}

#[tokio::test]
async fn a_wrong_manifest_digest_fails_before_any_download() {
    let mut f = Fixture::standard();
    f.wrong_manifest = true;
    let (mock, _) = f.serve().await;
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("build");
    let err = materialize::materialize(&session(&mock), &request(), &dir, &Options::default())
        .await
        .unwrap_err();
    assert!(matches!(
        err.downcast_ref::<MaterializeError>(),
        Some(MaterializeError::Manifest { .. })
    ));
    assert!(!dir.exists());
}

#[tokio::test]
async fn a_non_empty_directory_is_refused_unless_replace() {
    let (mock, _) = Fixture::standard().serve().await;
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("build");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("stale.txt"), b"old").unwrap();
    let err = materialize::materialize(&session(&mock), &request(), &dir, &Options::default())
        .await
        .unwrap_err();
    assert!(err.to_string().contains("not empty"), "{err}");
    assert!(mock.tool_calls().is_empty(), "refused before any call");

    let opts = Options {
        replace: true,
        ..Options::default()
    };
    materialize::materialize(&session(&mock), &request(), &dir, &opts)
        .await
        .unwrap();
    assert!(!dir.join("stale.txt").exists());
    assert!(dir.join("README.md").exists());
}

#[tokio::test]
async fn an_empty_existing_directory_is_used() {
    let (mock, _) = Fixture::standard().serve().await;
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("build");
    std::fs::create_dir_all(&dir).unwrap();
    materialize::materialize(&session(&mock), &request(), &dir, &Options::default())
        .await
        .unwrap();
    assert!(dir.join("bin/run").exists());
}

#[tokio::test]
async fn a_path_that_escapes_is_refused() {
    let mock = Mock::builder()
        .tools(CARBON_TOOLS)
        .start(|_, _| {
            common::handler(|_, _| {
                let e = ManifestEntry::file("../evil", "100644", &seal::blob_hash(b"x"), 1);
                let m = seal::manifest_hash(std::slice::from_ref(&e)).unwrap();
                Reply::Json(json!({"tree_id": "t", "manifest_sha256": m, "entries": [e], "next_offset": null}))
            })
        })
        .await;
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("build");
    let err = materialize::materialize(&session(&mock), &request(), &dir, &Options::default())
        .await
        .unwrap_err();
    assert!(err.to_string().contains("will not write"), "{err}");
    assert!(!tmp.path().join("evil").exists());
}

/// carbon-scm DEC-14 clause 6 (ADR-0014 D4): `--through` reads the lane as
/// though it ended at the checkpoint, on every page, and the copy is verified
/// and records it.
#[tokio::test]
async fn a_through_read_names_its_checkpoint_on_every_page_and_in_the_marker() {
    let (mock, manifest) = Fixture::standard().serve().await;
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("build");
    let mut req = request();
    req.through = Some("red".into());
    let report = materialize::materialize(&session(&mock), &req, &dir, &Options::default())
        .await
        .unwrap();
    assert!(report.manifest_verified);
    assert_eq!(report.manifest_sha256, manifest);
    assert_eq!(report.through, Some(json!({"name": "red", "sequence": 1})));
    assert_eq!(report.composition_hash, Some("c".repeat(64)));
    let calls = mock.tool_calls();
    assert!(calls.len() >= 2, "every page is read through it: {calls:?}");
    for (_, args) in &calls {
        assert_eq!(args["through"], "red", "{args}");
        assert_eq!(args["lane"], "cli/initial", "{args}");
    }
    let marker: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(dir.join(".carbon/materialized.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(marker["through"], "red", "{marker}");
    assert_eq!(marker["lane"], "cli/initial", "{marker}");
}

/// carbon-scm ADR-0006 D8 (Update of 2026-12-20, zaru ITEM-993): a lane's
/// copy records the composition hash it was read at (Carbon SCM R5.35) and
/// the manifest written, so `carbon lane land` can land that composition and
/// nothing else.
#[tokio::test]
async fn a_lane_copy_records_its_composition_and_manifest_in_the_marker() {
    let (mock, manifest) = Fixture::standard().serve().await;
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("build");
    materialize::materialize(&session(&mock), &request(), &dir, &Options::default())
        .await
        .unwrap();
    let marker: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(dir.join(".carbon/materialized.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(marker["composition_hash"], "c".repeat(64), "{marker}");
    assert_eq!(marker["manifest_sha256"], manifest, "{marker}");
}

/// The same: a lane whose composition hash changes between the pages of one
/// read was written to meanwhile, so the copy would be no one composition.
#[tokio::test]
async fn a_lane_whose_composition_changes_between_pages_writes_nothing() {
    let mut fixture = Fixture::standard();
    fixture.drift_composition = true;
    let (mock, _) = fixture.serve().await;
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("build");
    let err = materialize::materialize(&session(&mock), &request(), &dir, &Options::default())
        .await
        .unwrap_err();
    assert!(
        err.to_string()
            .contains("the lane changed while its pages were read"),
        "{err}"
    );
    assert!(!dir.exists());
}

#[tokio::test]
async fn a_whole_lane_answered_for_a_through_read_writes_nothing() {
    let mut fixture = Fixture::standard();
    fixture.ignore_through = true;
    let (mock, _) = fixture.serve().await;
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("build");
    let mut req = request();
    req.through = Some("red".into());
    let err = materialize::materialize(&session(&mock), &req, &dir, &Options::default())
        .await
        .unwrap_err();
    assert!(
        err.to_string()
            .contains("not the lane through checkpoint red"),
        "{err}"
    );
    assert!(!dir.exists());
}

#[test]
fn through_is_taken_only_with_a_lane() {
    use clap::Parser as _;
    let parse = |args: &[&str]| carbon_cli::cli::Cli::try_parse_from(args);
    assert!(parse(&["carbon", "materialize", "out", "--through", "red"]).is_err());
    assert!(
        parse(&[
            "carbon",
            "materialize",
            "out",
            "--lane",
            "fix/x",
            "--through",
            "red"
        ])
        .is_ok()
    );
}

/// carbon-scm ITEM-2: a perspective reaches trees.materialize, the manifest
/// digest is not recomputed, and the marker records the perspective.
#[tokio::test]
async fn a_perspective_is_passed_through_and_recorded_in_the_marker() {
    let (mock, _) = Fixture::standard().serve().await;
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("build");
    let mut req = Request::new("repos/x", Selector::Trunk);
    req.page_size = 2;
    req.perspective = Some("tests-only".into());
    let report = materialize::materialize(&session(&mock), &req, &dir, &Options::default())
        .await
        .unwrap();
    assert!(!report.manifest_verified);
    assert!(
        report
            .notes
            .iter()
            .any(|n| n.contains("the perspective tests-only lensed the answer")),
        "{:?}",
        report.notes
    );
    let calls = mock.tool_calls();
    assert!(!calls.is_empty());
    for (_, args) in &calls {
        assert_eq!(args["perspective"], "tests-only", "{args}");
        assert!(args.get("lane").is_none(), "{args}");
    }
    let marker: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(dir.join(".carbon/materialized.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(marker["perspective"], "tests-only", "{marker}");
}

/// What a tree holds at the marker's path is not written: the file there says
/// what this copy is, or there is none.
#[tokio::test]
async fn a_trees_own_file_at_the_markers_path_is_left_out() {
    const PATH: &str = ".carbon/materialized.json";
    let mut fx = Fixture::standard();
    let own = json!({"format": "carbon-materialized/1", "for_agents": true});
    fx.files
        .push((PATH, "100644", own.to_string().into_bytes()));
    let (mock, _) = fx.serve().await;
    let tmp = tempfile::tempdir().unwrap();
    for marker in [true, false] {
        let dir = tmp.path().join(marker.to_string());
        let options = Options {
            marker,
            ..Options::default()
        };
        let report = materialize::materialize(&session(&mock), &request(), &dir, &options)
            .await
            .unwrap();
        assert!(report.manifest_verified);
        assert!(
            report.skipped.iter().any(|s| s.starts_with(PATH)),
            "{:?}",
            report.skipped
        );
        let there = std::fs::read_to_string(dir.join(PATH)).ok();
        assert_eq!(there.is_some(), marker);
        if let Some(there) = there {
            let there: Value = serde_json::from_str(&there).unwrap();
            assert_eq!(there["manifest_sha256"], json!(report.manifest_sha256));
            assert!(there["for_agents"].is_null(), "{there}");
            // The record still says that the tree holds the file.
            assert!(there["entries"][PATH].is_string(), "{there}");
        }
    }
}

/// The same holds deeper in the tree, and in a submodule read with it.
#[tokio::test]
async fn a_file_at_a_markers_path_deeper_down_is_left_out_too() {
    let deep = [
        "src/.carbon/materialized.json",
        "vendor/lib/.carbon/materialized.json",
    ];
    let mut fx = Fixture::standard();
    for path in deep.into_iter().chain(["vendor/lib/own.txt"]) {
        fx.files.push((path, "100644", b"{}".to_vec()));
    }
    let (mock, _) = fx.serve().await;
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("build");
    let mut req = request();
    req.recurse = true;
    let report = materialize::materialize(&session(&mock), &req, &dir, &Options::default())
        .await
        .unwrap();
    for path in deep {
        assert!(!dir.join(path).exists(), "{path}");
        let is_named = report.skipped.iter().any(|s| s.starts_with(path));
        assert!(is_named, "{path}: {:?}", report.skipped);
    }
    assert!(dir.join("vendor/lib/own.txt").is_file());
    // The copy's own marker stands.
    assert!(dir.join(".carbon/materialized.json").is_file());
}

/// Without `replace`, what stands at the name by the time the copy is placed
/// stays, also when it was not there at the start.
#[tokio::test]
async fn a_folder_that_appears_meanwhile_is_kept() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("build");
    let appears = dir.clone();
    let manifest = seal::manifest_hash(&[]).unwrap();
    let mock = Mock::builder()
        .tools(CARBON_TOOLS)
        .start(move |_, _| {
            common::handler(move |_: &str, _: &Value| {
                std::fs::create_dir_all(&appears).unwrap();
                std::fs::write(appears.join("kept.txt"), "kept").unwrap();
                Reply::Json(json!({
                    "tree_id": "t-1", "path": "repos/x", "manifest_sha256": manifest,
                    "entries": [], "next_offset": null, "composition_hash": "c".repeat(64),
                }))
            })
        })
        .await;
    let made =
        materialize::materialize(&session(&mock), &request(), &dir, &Options::default()).await;
    assert!(made.is_err(), "{made:?}");
    let kept = std::fs::read_to_string(dir.join("kept.txt")).unwrap();
    assert_eq!(kept, "kept");
    assert_eq!(std::fs::read_dir(tmp.path()).unwrap().count(), 1);
}

/// zaru ITEM-914: a tree that holds `.carbon/` content of its own, such as the
/// Carbon pipelines at `.carbon/pipelines/*.yaml`, still gets a materialize
/// marker, and the marker records those files like any other entry. Its own
/// `.gitignore` is not written over the tree's folder, so git still sees the
/// pipelines.
#[tokio::test]
async fn a_tree_with_carbon_pipelines_keeps_them_and_still_gets_a_marker() {
    let mut fx = Fixture::standard();
    fx.files.push((
        ".carbon/pipelines/ci.yaml",
        "100644",
        b"on: push\n".to_vec(),
    ));
    let (mock, _) = fx.serve().await;
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("build");
    let report = materialize::materialize(&session(&mock), &request(), &dir, &Options::default())
        .await
        .unwrap();
    assert!(report.manifest_verified);
    assert_eq!(
        std::fs::read(dir.join(".carbon/pipelines/ci.yaml")).unwrap(),
        b"on: push\n"
    );
    let marker: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(dir.join(".carbon/materialized.json")).unwrap(),
    )
    .unwrap();
    assert!(
        marker["entries"][".carbon/pipelines/ci.yaml"].is_string(),
        "{marker}"
    );
    assert!(!dir.join(".carbon/.gitignore").exists());
    assert!(
        report
            .notes
            .iter()
            .all(|n| !n.contains("no materialize marker"))
    );
}
