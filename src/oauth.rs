//! OAuth sign-in (carbon-scm ADR-0008): the authorization-code flow with
//! PKCE that Carbon Forge serves to every MCP client, run from a terminal
//! with a loopback redirect. The grant is kept in the OS keychain only, and
//! its access token is refreshed before it runs out. Tokens still work
//! (ADR-0008 D2); this is the way in for people, not for CI.

use std::fmt;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, anyhow, bail};
use base64::Engine as _;
use reqwest::Url;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

/// How long `auth login` waits for the browser to come back.
pub const CALLBACK_TIMEOUT: Duration = Duration::from_secs(300);
/// Refresh an access token this close to its expiry.
pub const REFRESH_SKEW_SECS: i64 = 60;

/// An OAuth grant as the keychain keeps it (ADR-0008 D3). `Debug` never
/// shows a token.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Grant {
    pub kind: String,
    pub client_id: String,
    pub token_endpoint: String,
    #[serde(default)]
    pub revocation_endpoint: Option<String>,
    pub resource: String,
    pub access_token: String,
    /// Unix seconds.
    pub expires_at: i64,
    #[serde(default)]
    pub refresh_token: Option<String>,
}

impl fmt::Debug for Grant {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Grant")
            .field("client_id", &self.client_id)
            .field("resource", &self.resource)
            .field("expires_at", &self.expires_at)
            .field("access_token", &"<redacted>")
            .field("refresh_token", &"<redacted>")
            .finish()
    }
}

impl Grant {
    pub fn from_json(text: &str) -> Option<Self> {
        let g: Grant = serde_json::from_str(text).ok()?;
        (g.kind == "oauth").then_some(g)
    }

    pub fn to_json(&self) -> String {
        serde_json::to_string(self).expect("a grant serializes")
    }

    /// True when the access token expires within the refresh skew.
    pub fn needs_refresh(&self, now: i64) -> bool {
        self.expires_at - now <= REFRESH_SKEW_SECS
    }
}

/// Unix seconds now.
pub fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// What discovery found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuthServer {
    pub resource: String,
    pub authorization_endpoint: String,
    pub token_endpoint: String,
    pub registration_endpoint: String,
    pub revocation_endpoint: Option<String>,
}

pub fn http() -> Result<reqwest::Client> {
    reqwest::Client::builder()
        .user_agent(concat!("carbon-cli/", env!("CARGO_PKG_VERSION")))
        .timeout(Duration::from_secs(30))
        .build()
        .context("could not build an HTTP client")
}

async fn body_json(r: reqwest::Response) -> Option<Value> {
    let bytes = r.bytes().await.ok()?;
    serde_json::from_slice(&bytes).ok()
}

async fn get_json(http: &reqwest::Client, url: &str) -> Result<Option<Value>> {
    let r = http
        .get(url)
        .header("accept", "application/json")
        .send()
        .await
        .with_context(|| format!("could not reach {url}"))?;
    if !r.status().is_success() {
        return Ok(None);
    }
    Ok(body_json(r).await)
}

/// The protected-resource metadata URLs to try for an MCP URL (RFC 9728):
/// with the URL's path, then at the origin.
pub fn resource_metadata_urls(mcp_url: &str) -> Result<Vec<String>> {
    let u = Url::parse(mcp_url).with_context(|| format!("{mcp_url} is not a URL"))?;
    let origin = u.origin().ascii_serialization();
    let path = u.path().trim_end_matches('/');
    let mut out = Vec::new();
    if !path.is_empty() {
        out.push(format!(
            "{origin}/.well-known/oauth-protected-resource{path}"
        ));
    }
    out.push(format!("{origin}/.well-known/oauth-protected-resource"));
    Ok(out)
}

/// The authorization-server metadata URL for an issuer (RFC 8414).
pub fn server_metadata_url(issuer: &str) -> Result<String> {
    let u = Url::parse(issuer).with_context(|| format!("{issuer} is not a URL"))?;
    let path = u.path().trim_end_matches('/');
    Ok(format!(
        "{}/.well-known/oauth-authorization-server{path}",
        u.origin().ascii_serialization()
    ))
}

fn str_field(v: &Value, k: &str) -> Option<String> {
    v.get(k).and_then(Value::as_str).map(str::to_owned)
}

/// Find the authorization server for an MCP URL.
pub async fn discover(http: &reqwest::Client, mcp_url: &str) -> Result<AuthServer> {
    let mut prm = None;
    for url in resource_metadata_urls(mcp_url)? {
        if let Some(v) = get_json(http, &url).await? {
            prm = Some(v);
            break;
        }
    }
    let prm = prm.ok_or_else(|| {
        anyhow!("{mcp_url} publishes no OAuth metadata; sign in with a token: `carbon auth login --with-token`")
    })?;
    let resource = str_field(&prm, "resource").unwrap_or_else(|| mcp_url.to_string());
    let issuer = prm
        .get("authorization_servers")
        .and_then(Value::as_array)
        .and_then(|a| a.first())
        .and_then(Value::as_str)
        .ok_or_else(|| anyhow!("{mcp_url}'s OAuth metadata names no authorization server"))?
        .to_string();
    let meta_url = server_metadata_url(&issuer)?;
    let meta = get_json(http, &meta_url)
        .await?
        .ok_or_else(|| anyhow!("{meta_url} answered no authorization-server metadata"))?;
    let need = |k: &str| {
        str_field(&meta, k).ok_or_else(|| anyhow!("the authorization server names no {k}"))
    };
    let methods = meta
        .get("code_challenge_methods_supported")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    if !methods.iter().any(|m| m == "S256") {
        bail!("the authorization server does not offer PKCE S256");
    }
    Ok(AuthServer {
        resource,
        authorization_endpoint: need("authorization_endpoint")?,
        token_endpoint: need("token_endpoint")?,
        registration_endpoint: need("registration_endpoint").map_err(|_| {
            anyhow!("the authorization server offers no client registration; sign in with a token: `carbon auth login --with-token`")
        })?,
        revocation_endpoint: str_field(&meta, "revocation_endpoint"),
    })
}

fn random_b64(bytes: usize) -> Result<String> {
    let mut buf = vec![0u8; bytes];
    getrandom::getrandom(&mut buf).map_err(|e| anyhow!("no randomness from the OS: {e}"))?;
    Ok(base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(buf))
}

/// A PKCE verifier and its S256 challenge (RFC 7636).
pub fn pkce() -> Result<(String, String)> {
    let verifier = random_b64(32)?;
    Ok((verifier.clone(), challenge(&verifier)))
}

pub fn challenge(verifier: &str) -> String {
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()))
}

/// The longest note a sign-in carries, as the server holds it.
pub const LOGIN_NOTE_MAX: usize = 120;

/// The day, `YYYY-MM-DD` in UTC, of a Unix time in seconds.
pub fn utc_date(unix_secs: u64) -> String {
    // Days to civil date (Howard Hinnant's algorithm), for days >= 0.
    let z = (unix_secs / 86_400) as i64 + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!("{year:04}-{month:02}-{day:02}")
}

/// This machine's name: `HOSTNAME` or `COMPUTERNAME`, else `hostname`, else
/// "this machine".
pub fn host_name() -> String {
    let from_env = ["HOSTNAME", "COMPUTERNAME"]
        .iter()
        .filter_map(|k| std::env::var(k).ok())
        .map(|v| v.trim().to_string())
        .find(|v| !v.is_empty());
    from_env
        .or_else(|| {
            std::process::Command::new("hostname")
                .output()
                .ok()
                .filter(|o| o.status.success())
                .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
                .filter(|v| !v.is_empty())
        })
        .unwrap_or_else(|| "this machine".to_string())
}

/// The note a sign-in suggests when `--note` is not given:
/// "carbon CLI on <host>, <date>", the host cut so the note fits.
pub fn default_login_note(host: &str, date: &str) -> String {
    let fixed = "carbon CLI on ".len() + 2 + date.chars().count();
    let host: String = host
        .chars()
        .take(LOGIN_NOTE_MAX.saturating_sub(fixed))
        .collect();
    format!("carbon CLI on {host}, {date}")
}

/// The note this sign-in suggests to the consent page: `--note` trimmed, or
/// the default. A blank or over-long `--note` is refused before any request.
pub fn login_note(given: Option<&str>, host: &str, date: &str) -> Result<String> {
    match given {
        None => Ok(default_login_note(host, date)),
        Some(raw) => {
            let note = raw.trim();
            if note.is_empty() || note.chars().count() > LOGIN_NOTE_MAX {
                bail!("--note says what this sign-in is for: 1 to 120 characters, not only spaces");
            }
            Ok(note.to_string())
        }
    }
}

/// The authorization URL the browser opens. `note` is the suggested answer
/// to the consent page's "What is this for?", which you may change there.
pub fn authorize_url(
    a: &AuthServer,
    client_id: &str,
    redirect_uri: &str,
    challenge: &str,
    state: &str,
    note: &str,
) -> Result<String> {
    let mut u = Url::parse(&a.authorization_endpoint)
        .with_context(|| format!("{} is not a URL", a.authorization_endpoint))?;
    u.query_pairs_mut()
        .append_pair("response_type", "code")
        .append_pair("client_id", client_id)
        .append_pair("redirect_uri", redirect_uri)
        .append_pair("code_challenge", challenge)
        .append_pair("code_challenge_method", "S256")
        .append_pair("state", state)
        .append_pair("scope", "mcp")
        .append_pair("resource", &a.resource)
        .append_pair("note", note);
    Ok(u.to_string())
}

fn oauth_error(v: &Value, status: u16, what: &str) -> anyhow::Error {
    let err = str_field(v, "error").unwrap_or_else(|| format!("HTTP {status}"));
    match str_field(v, "error_description") {
        Some(d) => anyhow!("{what}: {err}: {d}"),
        None => anyhow!("{what}: {err}"),
    }
}

async fn register(http: &reqwest::Client, a: &AuthServer, redirect_uri: &str) -> Result<String> {
    let r = http
        .post(&a.registration_endpoint)
        .header("content-type", "application/json")
        .body(serde_json::to_vec(&json!({
            "client_name": "carbon CLI",
            "redirect_uris": [redirect_uri],
            "grant_types": ["authorization_code", "refresh_token"],
            "response_types": ["code"],
            "token_endpoint_auth_method": "none",
            "scope": "mcp",
        }))?)
        .send()
        .await
        .context("could not register with the authorization server")?;
    let status = r.status().as_u16();
    let v: Value = body_json(r).await.unwrap_or(Value::Null);
    if !(200..300).contains(&status) {
        return Err(oauth_error(&v, status, "client registration was refused"));
    }
    str_field(&v, "client_id").ok_or_else(|| anyhow!("client registration answered no client_id"))
}

async fn token_request(
    http: &reqwest::Client,
    endpoint: &str,
    form: &[(&str, &str)],
    what: &str,
) -> Result<Value> {
    let r = http
        .post(endpoint)
        .form(form)
        .send()
        .await
        .with_context(|| format!("{what}: could not reach the token endpoint"))?;
    let status = r.status().as_u16();
    let v: Value = body_json(r).await.unwrap_or(Value::Null);
    if !(200..300).contains(&status) {
        return Err(oauth_error(&v, status, what));
    }
    Ok(v)
}

fn grant_from(v: &Value, base: Grant) -> Result<Grant> {
    let access = str_field(v, "access_token")
        .ok_or_else(|| anyhow!("the token endpoint answered no access_token"))?;
    let expires_in = v.get("expires_in").and_then(Value::as_i64).unwrap_or(3600);
    Ok(Grant {
        access_token: access,
        expires_at: now() + expires_in,
        refresh_token: str_field(v, "refresh_token").or(base.refresh_token.clone()),
        ..base
    })
}

/// Refresh a grant's access token (ADR-0008 D3).
pub async fn refresh(http: &reqwest::Client, g: &Grant) -> Result<Grant> {
    let rt = g
        .refresh_token
        .as_deref()
        .ok_or_else(|| anyhow!("the sign-in holds no refresh token"))?;
    let v = token_request(
        http,
        &g.token_endpoint,
        &[
            ("grant_type", "refresh_token"),
            ("refresh_token", rt),
            ("client_id", &g.client_id),
            ("resource", &g.resource),
        ],
        "the refresh was refused",
    )
    .await?;
    grant_from(&v, g.clone())
}

/// Revoke a grant's refresh token, best effort (ADR-0008 D4).
pub async fn revoke(http: &reqwest::Client, g: &Grant) -> bool {
    let (Some(endpoint), Some(rt)) = (&g.revocation_endpoint, &g.refresh_token) else {
        return false;
    };
    http.post(endpoint)
        .form(&[
            ("token", rt.as_str()),
            ("token_type_hint", "refresh_token"),
            ("client_id", g.client_id.as_str()),
        ])
        .send()
        .await
        .map(|r| r.status().is_success())
        .unwrap_or(false)
}

/// True under Windows Subsystem for Linux, where the browser is Windows'.
fn is_wsl() -> bool {
    cfg!(target_os = "linux")
        && std::fs::read_to_string("/proc/sys/kernel/osrelease")
            .map(|r| r.to_ascii_lowercase().contains("microsoft"))
            .unwrap_or(false)
}

/// Open a URL in the default browser without waiting for it; false when no
/// opener could be started. The URL is always printed as well.
pub fn open_browser(url: &str) -> bool {
    let tries: Vec<(&str, Vec<&str>)> = if cfg!(target_os = "macos") {
        vec![("open", vec![url])]
    } else if cfg!(windows) {
        vec![("rundll32", vec!["url.dll,FileProtocolHandler", url])]
    } else if is_wsl() {
        vec![
            ("wslview", vec![url]),
            ("rundll32.exe", vec!["url.dll,FileProtocolHandler", url]),
        ]
    } else {
        vec![("xdg-open", vec![url])]
    };
    tries.into_iter().any(|(cmd, args)| {
        std::process::Command::new(cmd)
            .args(args)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .is_ok()
    })
}

/// The query of a callback request line (`GET /callback?code=..&state=.. HTTP/1.1`).
pub fn callback_query(request_line: &str) -> Option<Vec<(String, String)>> {
    let mut parts = request_line.split_whitespace();
    if parts.next()? != "GET" {
        return None;
    }
    let target = parts.next()?;
    let u = Url::parse(&format!("http://127.0.0.1{target}")).ok()?;
    if u.path() != "/callback" {
        return None;
    }
    Some(u.query_pairs().into_owned().collect())
}

const DONE_PAGE: &str = "<!doctype html><meta charset=utf-8><title>carbon</title><body style=\"font-family:system-ui;background:#09090b;color:#e4e4e7;display:grid;place-items:center;height:100vh;margin:0\"><div><h1 style=\"color:#10b981\">Signed in</h1><p>carbon is signed in. You can close this tab and return to the terminal.</p></div>";
const FAIL_PAGE: &str = "<!doctype html><meta charset=utf-8><title>carbon</title><body style=\"font-family:system-ui;background:#09090b;color:#e4e4e7;display:grid;place-items:center;height:100vh;margin:0\"><div><h1>Not signed in</h1><p>The sign-in did not complete. The terminal says why.</p></div>";

async fn respond(stream: &mut tokio::net::TcpStream, status: &str, body: &str) {
    let resp = format!(
        "HTTP/1.1 {status}\r\ncontent-type: text/html; charset=utf-8\r\ncontent-length: {}\r\nconnection: close\r\ncache-control: no-store\r\n\r\n{body}",
        body.len()
    );
    let _ = stream.write_all(resp.as_bytes()).await;
    let _ = stream.shutdown().await;
}

/// Wait on the listener for the browser's redirect; answer the code.
async fn wait_for_code(listener: tokio::net::TcpListener, state: &str) -> Result<String> {
    loop {
        let (mut stream, _) = listener.accept().await?;
        let mut buf = vec![0u8; 8192];
        let n = stream.read(&mut buf).await.unwrap_or(0);
        let head = String::from_utf8_lossy(&buf[..n]);
        let line = head.lines().next().unwrap_or("");
        let Some(q) = callback_query(line) else {
            respond(&mut stream, "404 Not Found", "").await;
            continue;
        };
        let get = |k: &str| q.iter().find(|(a, _)| a == k).map(|(_, v)| v.clone());
        if get("state").as_deref() != Some(state) {
            respond(&mut stream, "400 Bad Request", FAIL_PAGE).await;
            bail!("the browser came back with the wrong state; nothing was stored");
        }
        if let Some(e) = get("error") {
            respond(&mut stream, "400 Bad Request", FAIL_PAGE).await;
            let d = get("error_description").unwrap_or_default();
            bail!("the sign-in was refused: {e} {d}");
        }
        let Some(code) = get("code") else {
            respond(&mut stream, "400 Bad Request", FAIL_PAGE).await;
            bail!("the browser came back with no code; nothing was stored");
        };
        respond(&mut stream, "200 OK", DONE_PAGE).await;
        return Ok(code);
    }
}

/// Sign in through the browser (ADR-0008 D1). `announce` is shown the URL;
/// `note` is the consent page's suggested note.
pub async fn login(
    http: &reqwest::Client,
    mcp_url: &str,
    open: bool,
    note: &str,
    announce: impl Fn(&str, bool),
) -> Result<Grant> {
    let a = discover(http, mcp_url).await?;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .context("could not listen on 127.0.0.1 for the sign-in redirect")?;
    let port = listener.local_addr()?.port();
    let redirect_uri = format!("http://127.0.0.1:{port}/callback");
    let client_id = register(http, &a, &redirect_uri).await?;
    let (verifier, chal) = pkce()?;
    let state = random_b64(16)?;
    let url = authorize_url(&a, &client_id, &redirect_uri, &chal, &state, note)?;
    let opened = open && open_browser(&url);
    announce(&url, opened);
    let code = tokio::time::timeout(CALLBACK_TIMEOUT, wait_for_code(listener, &state))
        .await
        .map_err(|_| anyhow!("no sign-in came back within five minutes; nothing was stored"))??;
    let v = token_request(
        http,
        &a.token_endpoint,
        &[
            ("grant_type", "authorization_code"),
            ("code", &code),
            ("redirect_uri", &redirect_uri),
            ("client_id", &client_id),
            ("code_verifier", &verifier),
            ("resource", &a.resource),
        ],
        "the code exchange was refused",
    )
    .await?;
    grant_from(
        &v,
        Grant {
            kind: "oauth".into(),
            client_id,
            token_endpoint: a.token_endpoint,
            revocation_endpoint: a.revocation_endpoint,
            resource: a.resource,
            access_token: String::new(),
            expires_at: 0,
            refresh_token: None,
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pkce_challenge_is_rfc7636() {
        // RFC 7636 appendix B.
        assert_eq!(
            challenge("dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk"),
            "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM"
        );
        let (v, c) = pkce().unwrap();
        assert_eq!(v.len(), 43);
        assert_eq!(challenge(&v), c);
    }

    #[test]
    fn discovery_urls() {
        assert_eq!(
            resource_metadata_urls("https://carbonforge.dev/api/mcp").unwrap(),
            vec![
                "https://carbonforge.dev/.well-known/oauth-protected-resource/api/mcp",
                "https://carbonforge.dev/.well-known/oauth-protected-resource"
            ]
        );
        assert_eq!(
            server_metadata_url("https://carbonforge.dev").unwrap(),
            "https://carbonforge.dev/.well-known/oauth-authorization-server"
        );
    }

    #[test]
    fn callback_lines() {
        let q = callback_query("GET /callback?code=abc&state=xyz HTTP/1.1").unwrap();
        assert!(q.contains(&("code".into(), "abc".into())));
        assert!(callback_query("GET /favicon.ico HTTP/1.1").is_none());
        assert!(callback_query("POST /callback?code=a HTTP/1.1").is_none());
    }

    #[test]
    fn grants_round_trip_and_never_debug_tokens() {
        let g = Grant {
            kind: "oauth".into(),
            client_id: "c".into(),
            token_endpoint: "https://x/token".into(),
            revocation_endpoint: None,
            resource: "https://x/api/mcp".into(),
            access_token: "secret-access".into(),
            expires_at: 1000,
            refresh_token: Some("secret-refresh".into()),
        };
        assert_eq!(Grant::from_json(&g.to_json()), Some(g.clone()));
        assert!(Grant::from_json("plain-token").is_none());
        let d = format!("{g:?}");
        assert!(!d.contains("secret"), "{d}");
        assert!(g.needs_refresh(950) && !g.needs_refresh(900));
    }

    #[test]
    fn authorize_url_carries_pkce_and_resource() {
        let a = AuthServer {
            resource: "https://carbonforge.dev/api/mcp".into(),
            authorization_endpoint: "https://carbonforge.dev/api/oauth/authorize".into(),
            token_endpoint: String::new(),
            registration_endpoint: String::new(),
            revocation_endpoint: None,
        };
        let u = authorize_url(
            &a,
            "cid",
            "http://127.0.0.1:5/callback",
            "ch",
            "st",
            "carbon CLI on build-01, 2026-12-16",
        )
        .unwrap();
        for part in [
            "response_type=code",
            "client_id=cid",
            "code_challenge=ch",
            "code_challenge_method=S256",
            "state=st",
            "scope=mcp",
            "resource=https%3A%2F%2Fcarbonforge.dev%2Fapi%2Fmcp",
            "note=carbon+CLI+on+build-01%2C+2026-12-16",
        ] {
            assert!(u.contains(part), "{u} lacks {part}");
        }
    }

    #[test]
    fn the_default_note_names_the_cli_the_host_and_the_day() {
        assert_eq!(
            default_login_note("build-01", "2026-12-16"),
            "carbon CLI on build-01, 2026-12-16"
        );
        let long = default_login_note(&"h".repeat(300), "2026-12-16");
        assert_eq!(long.chars().count(), LOGIN_NOTE_MAX);
        assert!(long.ends_with(", 2026-12-16"), "{long}");
    }

    #[test]
    fn utc_dates_come_from_the_epoch_day() {
        assert_eq!(utc_date(0), "1970-01-01");
        assert_eq!(utc_date(20_438 * 86_400 + 3_600), "2025-12-16");
        assert_eq!(utc_date(20_803 * 86_400), "2026-12-16");
        assert_eq!(utc_date(11_016 * 86_400), "2000-02-29");
    }

    #[test]
    fn a_note_is_trimmed_and_refused_when_blank_or_long() {
        assert_eq!(
            login_note(Some("  ci on build-01  "), "h", "2026-12-16").unwrap(),
            "ci on build-01"
        );
        assert_eq!(
            login_note(None, "build-01", "2026-12-16").unwrap(),
            "carbon CLI on build-01, 2026-12-16"
        );
        for bad in ["", "   ", &"n".repeat(121)] {
            let e = login_note(Some(bad), "h", "2026-12-16")
                .unwrap_err()
                .to_string();
            assert!(e.contains("1 to 120 characters"), "{e}");
        }
    }
}
