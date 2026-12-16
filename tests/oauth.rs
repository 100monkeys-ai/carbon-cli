//! The OAuth sign-in (carbon-scm ADR-0008) against a mock authorization
//! server that speaks what Carbon Forge serves: protected-resource and
//! authorization-server metadata, dynamic registration, PKCE S256, a
//! loopback redirect, and refresh.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use axum::extract::{Form, State};
use axum::routing::{get, post};
use axum::{Json, Router};
use carbon_cli::oauth;
use serde_json::{Value, json};

/// Each request the mock took: its endpoint and its fields.
type Seen = Arc<Mutex<Vec<(String, HashMap<String, String>)>>>;

#[derive(Clone, Default)]
struct As {
    base: Arc<Mutex<String>>,
    seen: Seen,
}

async fn prm(State(s): State<As>) -> Json<Value> {
    let b = s.base.lock().unwrap().clone();
    Json(json!({"resource": format!("{b}/api/mcp"), "authorization_servers": [b]}))
}

async fn meta(State(s): State<As>) -> Json<Value> {
    let b = s.base.lock().unwrap().clone();
    Json(json!({
        "issuer": b,
        "authorization_endpoint": format!("{b}/authorize"),
        "token_endpoint": format!("{b}/token"),
        "registration_endpoint": format!("{b}/register"),
        "revocation_endpoint": format!("{b}/revoke"),
        "code_challenge_methods_supported": ["S256"],
    }))
}

async fn register(State(s): State<As>, Json(body): Json<Value>) -> Json<Value> {
    let mut m = HashMap::new();
    m.insert(
        "redirect_uri".to_string(),
        body["redirect_uris"][0].as_str().unwrap().to_string(),
    );
    m.insert(
        "auth_method".to_string(),
        body["token_endpoint_auth_method"]
            .as_str()
            .unwrap()
            .to_string(),
    );
    s.seen.lock().unwrap().push(("register".into(), m));
    Json(json!({"client_id": "client-1"}))
}

async fn token_ok(State(s): State<As>, Form(f): Form<HashMap<String, String>>) -> Json<Value> {
    s.seen.lock().unwrap().push(("token".into(), f.clone()));
    if f["grant_type"] == "authorization_code" {
        Json(json!({"access_token": "access-1", "expires_in": 3600, "refresh_token": "refresh-1"}))
    } else {
        Json(json!({"access_token": "access-2", "expires_in": 3600, "refresh_token": "refresh-2"}))
    }
}

async fn serve() -> As {
    let st = As::default();
    let app = Router::new()
        .route("/.well-known/oauth-protected-resource/api/mcp", get(prm))
        .route("/.well-known/oauth-authorization-server", get(meta))
        .route("/register", post(register))
        .route("/token", post(token_ok))
        .with_state(st.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    *st.base.lock().unwrap() = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    st
}

#[tokio::test]
async fn signs_in_through_a_loopback_redirect_and_refreshes() {
    let st = serve().await;
    let mcp = format!("{}/api/mcp", st.base.lock().unwrap());
    let http = oauth::http().unwrap();
    let authorize: Arc<Mutex<String>> = Arc::default();
    let seen_url = authorize.clone();
    let grant = oauth::login(&http, &mcp, false, "ci on build-01", move |url, opened| {
        assert!(!opened, "--no-browser opens nothing");
        *seen_url.lock().unwrap() = url.to_string();
        // Play the browser: follow the authorization to the loopback redirect.
        let u = reqwest::Url::parse(url).unwrap();
        let q: HashMap<String, String> = u.query_pairs().into_owned().collect();
        assert_eq!(
            q["note"], "ci on build-01",
            "the consent page's suggested note"
        );
        let back = format!("{}?code=the-code&state={}", q["redirect_uri"], q["state"]);
        tokio::spawn(async move {
            reqwest::get(&back).await.unwrap();
        });
    })
    .await
    .unwrap();
    assert_eq!(grant.access_token, "access-1");
    assert_eq!(grant.refresh_token.as_deref(), Some("refresh-1"));
    assert_eq!(grant.client_id, "client-1");
    assert_eq!(grant.resource, mcp);

    let url = authorize.lock().unwrap().clone();
    let q: HashMap<String, String> = reqwest::Url::parse(&url)
        .unwrap()
        .query_pairs()
        .into_owned()
        .collect();
    assert_eq!(q["code_challenge_method"], "S256");
    assert_eq!(q["resource"], mcp);
    assert!(q["redirect_uri"].starts_with("http://127.0.0.1:"));

    let seen = st.seen.lock().unwrap().clone();
    assert_eq!(seen[0].0, "register");
    assert_eq!(seen[0].1["auth_method"], "none");
    assert_eq!(seen[0].1["redirect_uri"], q["redirect_uri"]);
    let exchange = &seen[1].1;
    assert_eq!(exchange["grant_type"], "authorization_code");
    assert_eq!(exchange["resource"], mcp);
    assert_eq!(
        oauth::challenge(&exchange["code_verifier"]),
        q["code_challenge"],
        "the verifier matches the challenge"
    );

    let fresh = oauth::refresh(&http, &grant).await.unwrap();
    assert_eq!(fresh.access_token, "access-2");
    assert_eq!(fresh.refresh_token.as_deref(), Some("refresh-2"));
    let r = &st.seen.lock().unwrap()[2].1;
    assert_eq!(r["grant_type"], "refresh_token");
    assert_eq!(r["refresh_token"], "refresh-1");
}

#[tokio::test]
async fn a_wrong_state_stores_nothing() {
    let st = serve().await;
    let mcp = format!("{}/api/mcp", st.base.lock().unwrap());
    let http = oauth::http().unwrap();
    let err = oauth::login(&http, &mcp, false, "a note", |url, _| {
        let u = reqwest::Url::parse(url).unwrap();
        let q: HashMap<String, String> = u.query_pairs().into_owned().collect();
        let back = format!("{}?code=x&state=forged", q["redirect_uri"]);
        tokio::spawn(async move {
            let _ = reqwest::get(&back).await;
        });
    })
    .await
    .unwrap_err();
    assert!(err.to_string().contains("wrong state"), "{err}");
}
