//! zaru ITEM-1746: processes sharing one profile renew its credential once.
//! zaru ITEM-2079: an exchanged token is renewed once near its end, and a
//! token that cannot be kept is said.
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

const SEAT_GRANT: &str = "6f1c2a3b-0000-4000-8000-0000000000a1";

/// A server whose `tokens.exchange` answers a token of `expires_in` seconds.
async fn exchange_server(expires_in: i64) -> Mock {
    let mut tools = CARBON_TOOLS.to_vec();
    tools.push("tokens.exchange");
    Mock::builder()
        .tools(&tools)
        .accept(&["access-1", "access-2", "exch_minted"])
        .start(move |_, _| {
            handler(move |name, args| match name {
                "tokens.exchange" => Reply::Json(json!({
                    "access_token": "exch_minted",
                    "token_type": "Bearer",
                    "expires_in": expires_in,
                    "grant": {"id": SEAT_GRANT, "seat": "worker-5"},
                    "session": {"id": "6f1c2a3b-0000-4000-8000-0000000000d4", "label": args["session_label"]}
                })),
                _ => Reply::Json(json!({"tool": name, "arguments": args})),
            })
        })
        .await
}

fn seat_config(dir: &Path, url: &str) -> std::path::PathBuf {
    let config = dir.join("config.toml");
    std::fs::write(
        &config,
        format!(
            "[profiles.worker-5]\nserver = \"{url}\"\nworkspace = \"w-5\"\ngrant = \"{SEAT_GRANT}\"\n"
        ),
    )
    .unwrap();
    config
}

/// One `carbon --profile worker-5 lane get x`, waited for.
async fn one_call(store: &Path, config: &Path, env: &[(&str, &str)]) -> Output {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_carbon"));
    cmd.args(["--profile", "worker-5", "lane", "get", "x"]);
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
        .env("CARBON_CACHE_DIR", config.with_file_name("cache"))
        .env("CARBON_SITE_URL", "http://127.0.0.1:9");
    for (k, v) in env {
        cmd.env(k, v);
    }
    tokio::task::spawn_blocking(move || cmd.output().unwrap())
        .await
        .unwrap()
}

fn exchanges(mock: &Mock) -> usize {
    mock.tool_calls()
        .into_iter()
        .filter(|(n, _)| n == "tokens.exchange")
        .count()
}

/// zaru ITEM-2079: an exchanged token never outlives the sign-in it was
/// exchanged with, so a sign-in with minutes left is renewed first.
#[tokio::test(flavor = "multi_thread")]
async fn a_sign_in_near_its_end_is_renewed_before_the_exchange() {
    let mock = exchange_server(3600).await;
    let (token_url, presented) = token_endpoint().await;
    let tmp = tempfile::tempdir().unwrap();
    let config = seat_config(tmp.path(), &mock.url);
    let account = carbon_cli::auth::account(&mock.url, None);
    let sign_in = json!({
        "kind": "oauth",
        "client_id": "client-1",
        "token_endpoint": token_url,
        "resource": mock.url,
        "access_token": "access-1",
        "expires_at": carbon_cli::oauth::now() + 200,
        "refresh_token": "refresh-1",
    });
    let file = format!("{}.json", &hex::encode(Sha256::digest(&account))[..32]);
    std::fs::write(
        tmp.path().join(file),
        json!({"account": account, "secret": sign_in.to_string()}).to_string(),
    )
    .unwrap();

    let out = one_call(tmp.path(), &config, &[]).await;

    assert_all_ok(&[out]);
    assert_eq!(*presented.lock().unwrap(), ["refresh-1"]);
    let bearer = mock
        .requests()
        .into_iter()
        .find(|r| r.method == "tools/call" && r.body["params"]["name"] == "tokens.exchange")
        .map(|r| r.headers["authorization"].clone());
    assert_eq!(bearer.as_deref(), Some("Bearer access-2"));
    assert_eq!(exchanges(&mock), 1);
}

/// zaru ITEM-2079: near the end of the credential a new exchange answers a
/// token that ends at the same moment. It is used to its end, not exchanged
/// again on each call.
#[tokio::test(flavor = "multi_thread")]
async fn a_token_that_ends_with_its_credential_is_used_to_its_end() {
    let mock = exchange_server(50).await;
    let tmp = tempfile::tempdir().unwrap();
    let config = seat_config(tmp.path(), &mock.url);

    for _ in 0..3 {
        let out = one_call(tmp.path(), &config, &[("CARBON_TOKEN", TOKEN)]).await;
        assert_all_ok(&[out]);
    }

    assert_eq!(exchanges(&mock), 1);
}

/// zaru ITEM-1787: the exchange asks for no tool list, which is most of what a
/// server sends for it.
#[tokio::test(flavor = "multi_thread")]
async fn an_exchange_asks_for_no_tool_list() {
    let mock = exchange_server(3600).await;
    let tmp = tempfile::tempdir().unwrap();
    let config = seat_config(tmp.path(), &mock.url);

    let out = one_call(tmp.path(), &config, &[("CARBON_TOKEN", TOKEN)]).await;

    assert_all_ok(&[out]);
    let before: Vec<String> = mock
        .requests()
        .into_iter()
        .take_while(|r| r.body["params"]["name"] != "tokens.exchange")
        .map(|r| r.method)
        .collect();
    assert_eq!(before, ["initialize", "notifications/initialized"]);
    assert_eq!(exchanges(&mock), 1);
}

/// zaru ITEM-2079: a renewal comes before the held token's end, so when the
/// server is too busy to exchange, the call goes on with the held one.
#[tokio::test(flavor = "multi_thread")]
async fn a_renewal_the_server_is_too_busy_for_leaves_the_held_token_in_use() {
    let mut tools = CARBON_TOOLS.to_vec();
    tools.push("tokens.exchange");
    let mock = Mock::builder()
        .tools(&tools)
        .accept(&["exch_held"])
        .rate_limit(1)
        .start(|_, _| handler(|name, args| Reply::Json(json!({"tool": name, "arguments": args}))))
        .await;
    let tmp = tempfile::tempdir().unwrap();
    let config = seat_config(tmp.path(), &mock.url);
    let account = carbon_cli::auth::held_account(&mock.url, "worker-5", None);
    let held = json!({
        "access_token": "exch_held",
        "expires_at": carbon_cli::oauth::now() + 50,
        "grant": SEAT_GRANT,
        "seat": "worker-5",
        "session": "6f1c2a3b-0000-4000-8000-0000000000d4",
    });
    let file = format!("{}.json", &hex::encode(Sha256::digest(&account))[..32]);
    std::fs::write(
        tmp.path().join(file),
        json!({"account": account, "secret": held.to_string()}).to_string(),
    )
    .unwrap();

    let out = one_call(tmp.path(), &config, &[("CARBON_TOKEN", TOKEN)]).await;

    assert_all_ok(&[out]);
    assert_eq!(mock.limited(), 1);
    let last = mock.requests().pop().unwrap();
    assert_eq!(last.headers["authorization"], "Bearer exch_held");
}

/// A busy seat is waited for only where there is no token to go on with.
#[tokio::test(flavor = "multi_thread")]
async fn a_renewal_that_finds_its_seat_busy_goes_on_with_the_held_token_at_once() {
    let mock = exchange_server(3600).await;
    mock.changes.seat_is_busy("tokens.exchange", usize::MAX);
    let tmp = tempfile::tempdir().unwrap();
    let config = seat_config(tmp.path(), &mock.url);
    let account = carbon_cli::auth::held_account(&mock.url, "worker-5", None);
    let held = json!({
        "access_token": "exch_minted",
        "expires_at": carbon_cli::oauth::now() + 50,
        "grant": SEAT_GRANT,
        "seat": "worker-5",
        "session": "6f1c2a3b-0000-4000-8000-0000000000d4",
    });
    let file = format!("{}.json", &hex::encode(Sha256::digest(&account))[..32]);
    std::fs::write(
        tmp.path().join(file),
        json!({"account": account, "secret": held.to_string()}).to_string(),
    )
    .unwrap();

    let out = one_call(tmp.path(), &config, &[("CARBON_TOKEN", TOKEN)]).await;

    assert_all_ok(&[out]);
    assert_eq!(exchanges(&mock), 1);
    let last = mock.requests().pop().unwrap();
    assert_eq!(last.headers["authorization"], "Bearer exch_minted");
}

/// zaru ITEM-2079: a token that could not be kept makes each call open a new
/// session, so the call says so; it still runs.
#[tokio::test(flavor = "multi_thread")]
async fn a_token_that_cannot_be_kept_is_said() {
    let mock = exchange_server(3600).await;
    let tmp = tempfile::tempdir().unwrap();
    let config = seat_config(tmp.path(), &mock.url);
    // The store's directory cannot be made: a file stands in its place.
    let blocked = tmp.path().join("blocked");
    std::fs::write(&blocked, "").unwrap();

    let out = one_call(&blocked.join("tokens"), &config, &[("CARBON_TOKEN", TOKEN)]).await;

    let said = String::from_utf8_lossy(&out.stderr).into_owned();
    assert_all_ok(&[out]);
    assert!(
        said.contains("The token of the profile `worker-5` was not kept"),
        "{said}"
    );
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
