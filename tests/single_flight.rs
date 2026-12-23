//! zaru ITEM-1746: processes sharing one profile renew its credential once.
//! Each server here listens on 127.0.0.1; each process is the real binary.

mod common;

use std::collections::HashMap;
use std::path::Path;
use std::process::{Command, Output};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::extract::{Form, State};
use axum::http::StatusCode;
use axum::routing::post;
use axum::{Json, Router};
use common::{CARBON_TOOLS, Mock, Reply, TOKEN, handler};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

const FLEET: usize = 8;

/// The refresh tokens presented to the token endpoint, in order.
type Presented = Arc<Mutex<Vec<String>>>;

/// A token endpoint whose refresh tokens work once, as Carbon Forge's do.
async fn token_endpoint() -> (String, Presented) {
    async fn token(
        State(seen): State<Presented>,
        Form(f): Form<HashMap<String, String>>,
    ) -> (StatusCode, Json<Value>) {
        let first = {
            let mut s = seen.lock().unwrap();
            s.push(f["refresh_token"].clone());
            s.len() == 1
        };
        tokio::time::sleep(Duration::from_millis(300)).await;
        if first && f["refresh_token"] == "refresh-1" {
            (
                StatusCode::OK,
                Json(
                    json!({"access_token": "access-2", "expires_in": 3600, "refresh_token": "refresh-2"}),
                ),
            )
        } else {
            (
                StatusCode::BAD_REQUEST,
                Json(json!({"error": "invalid_grant"})),
            )
        }
    }
    let seen = Presented::default();
    let app = Router::new()
        .route("/token", post(token))
        .with_state(seen.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/token", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (url, seen)
}

/// Start `FLEET` processes at once on one file store and wait for them all.
async fn fleet(args: &[&str], store: &Path, config: &Path, env: &[(&str, &str)]) -> Vec<Output> {
    let mut running = Vec::new();
    for n in 0..FLEET {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_carbon"));
        cmd.args(args);
        for k in [
            "CARBON_WORKSPACE",
            "CARBON_TREE",
            "CARBON_INSTANCE",
            "CARBON_PROFILE",
            "CARBON_SESSION",
            "CARBON_TOKEN",
            "CARBON_SERVER",
        ] {
            cmd.env_remove(k);
        }
        cmd.env("CARBON_KEYRING", "file")
            .env("CARBON_TOKEN_DIR", store)
            .env("CARBON_SYSTEMD_CREDS", "off")
            .env("CARBON_CONFIG", config)
            .env("CARBON_CACHE_DIR", store.join(format!("cache-{n}")))
            .env("CARBON_SITE_URL", "http://127.0.0.1:9");
        for (k, v) in env {
            cmd.env(k, v);
        }
        running.push(tokio::task::spawn_blocking(move || cmd.output().unwrap()));
    }
    let mut out = Vec::new();
    for r in running {
        out.push(r.await.unwrap());
    }
    out
}

fn assert_all_ok(out: &[Output]) {
    for o in out {
        assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn processes_sharing_an_expired_sign_in_refresh_it_once() {
    let mock = Mock::builder()
        .tools(CARBON_TOOLS)
        .accept(&["access-2"])
        .start(|_, _| handler(|name, args| Reply::Json(json!({"tool": name, "arguments": args}))))
        .await;
    let (token_url, presented) = token_endpoint().await;
    let tmp = tempfile::tempdir().unwrap();
    let account = carbon_cli::auth::account(&mock.url, None);
    let grant = json!({
        "kind": "oauth",
        "client_id": "client-1",
        "token_endpoint": token_url,
        "resource": mock.url,
        "access_token": "access-1",
        "expires_at": 1,
        "refresh_token": "refresh-1",
    });
    let file = format!("{}.json", &hex::encode(Sha256::digest(&account))[..32]);
    std::fs::write(
        tmp.path().join(file),
        json!({"account": account, "secret": grant.to_string()}).to_string(),
    )
    .unwrap();

    let out = fleet(
        &["-w", "w-5", "lane", "get", "x"],
        tmp.path(),
        &tmp.path().join("no-config.toml"),
        &[("CARBON_SERVER", mock.url.as_str())],
    )
    .await;

    assert_eq!(*presented.lock().unwrap(), ["refresh-1"]);
    assert_all_ok(&out);
}

#[tokio::test(flavor = "multi_thread")]
async fn processes_sharing_a_grant_profile_exchange_once() {
    const GRANT: &str = "6f1c2a3b-0000-4000-8000-0000000000a1";
    let mut tools = CARBON_TOOLS.to_vec();
    tools.push("tokens.exchange");
    let mock = Mock::builder()
        .tools(&tools)
        .accept(&["exch_minted"])
        .start(|_, _| {
            handler(|name, args| match name {
                "tokens.exchange" => {
                    Reply::Json(json!({
                        "access_token": "exch_minted",
                        "token_type": "Bearer",
                        "expires_in": 3600,
                        "expires_at": "2099-01-01T00:00:00Z",
                        "grant": {"id": GRANT, "seat": "worker-5"},
                        "session": {"id": "6f1c2a3b-0000-4000-8000-0000000000d4", "label": args["session_label"]}
                    }))
                }
                _ => Reply::Json(json!({"tool": name, "arguments": args})),
            })
        })
        .await;
    let tmp = tempfile::tempdir().unwrap();
    let config = tmp.path().join("config.toml");
    std::fs::write(
        &config,
        format!(
            "[profiles.worker-5]\nserver = \"{}\"\nworkspace = \"w-5\"\ngrant = \"{GRANT}\"\n",
            mock.url
        ),
    )
    .unwrap();

    let out = fleet(
        &["--profile", "worker-5", "lane", "get", "x"],
        tmp.path(),
        &config,
        &[("CARBON_TOKEN", TOKEN)],
    )
    .await;

    assert_all_ok(&out);
    let exchanges = mock
        .tool_calls()
        .into_iter()
        .filter(|(n, _)| n == "tokens.exchange")
        .count();
    assert_eq!(exchanges, 1);
}
