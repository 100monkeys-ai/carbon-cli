//! The token broker of a spawned child (Carbon Forge ADR-0234 D3, D4.1, as
//! amended 2026-12-19). `carbon spawn` stays running beside the child it
//! starts and holds the child's current token: it renews it before it
//! expires, and answers it to the child's own `carbon` on a Unix socket in
//! the child's private directory. The token is in no environment variable
//! and no file: the child's CLI profile names the socket (a broker-backed
//! profile), and the child's MCP client config runs `carbon mcp proxy`,
//! which asks the socket on each request. When the broker exits, the socket
//! goes, and every call the child makes fails closed.

use std::path::Path;
use std::sync::Arc;

#[cfg(unix)]
use anyhow::Context;
#[cfg(not(unix))]
use anyhow::bail;
use anyhow::{Result, anyhow};
use tokio::io::{AsyncBufReadExt as _, AsyncWriteExt as _, BufReader};
use tokio::sync::RwLock;

use crate::auth::Token;
use crate::mcp::{self, McpError, ToolInfo};

/// The socket's file name in the child's directory.
pub const SOCKET: &str = "broker.sock";

/// The one request the broker answers.
#[cfg(unix)]
const ASK: &[u8] = b"token\n";

/// Ask the broker at `socket` for the child's current token. A broker that
/// is gone is an error, never a fallback to any other credential.
#[cfg(unix)]
pub async fn fetch(socket: &Path) -> Result<Token> {
    let gone = || {
        anyhow!(
            "this child's token broker at {} is gone: the `carbon spawn` that started it has exited, so the child has no token",
            socket.display()
        )
    };
    let mut stream = tokio::net::UnixStream::connect(socket)
        .await
        .map_err(|_| gone())?;
    stream.write_all(ASK).await.map_err(|_| gone())?;
    let mut line = String::new();
    BufReader::new(stream)
        .read_line(&mut line)
        .await
        .map_err(|_| gone())?;
    if line.trim().is_empty() {
        return Err(gone());
    }
    Token::new(line.trim())
}

#[cfg(not(unix))]
pub async fn fetch(socket: &Path) -> Result<Token> {
    bail!(
        "a broker-backed profile needs a Unix socket, which this platform has not ({})",
        socket.display()
    )
}

/// A running broker: the socket it listens on, and the token it answers.
pub struct Broker {
    pub current: Arc<RwLock<Token>>,
    task: tokio::task::JoinHandle<()>,
}

impl Broker {
    /// Listen on `socket` (owner-only) and answer `token` until stopped.
    #[cfg(unix)]
    pub fn start(socket: &Path, token: Token) -> Result<Self> {
        use std::os::unix::fs::PermissionsExt as _;
        let listener = tokio::net::UnixListener::bind(socket)
            .with_context(|| format!("cannot open the token broker at {}", socket.display()))?;
        std::fs::set_permissions(socket, std::fs::Permissions::from_mode(0o600))
            .with_context(|| format!("cannot restrict {}", socket.display()))?;
        let current = Arc::new(RwLock::new(token));
        let held = current.clone();
        let task = tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let held = held.clone();
                tokio::spawn(async move {
                    let (read, mut write) = stream.into_split();
                    let mut line = String::new();
                    if BufReader::new(read).read_line(&mut line).await.is_err() {
                        return;
                    }
                    if line.as_bytes() != ASK {
                        return;
                    }
                    let token = held.read().await.expose().to_string();
                    let _ = write.write_all(format!("{token}\n").as_bytes()).await;
                });
            }
        });
        Ok(Self { current, task })
    }

    #[cfg(not(unix))]
    pub fn start(_socket: &Path, _token: Token) -> Result<Self> {
        bail!(
            "carbon spawn needs a Unix socket for the child's token broker, which this platform has not"
        )
    }

    /// Answer `token` from now on.
    pub async fn replace(&self, token: Token) {
        *self.current.write().await = token;
    }

    /// Stop answering; the socket file is the caller's to remove.
    pub fn stop(&self) {
        self.task.abort();
    }
}

/// The client `carbon mcp proxy` forwards with.
fn proxy_http() -> Result<reqwest::Client> {
    reqwest::Client::builder()
        .user_agent(concat!("carbon/", env!("CARGO_PKG_VERSION"), " mcp-proxy"))
        .connect_timeout(std::time::Duration::from_secs(15))
        .timeout(std::time::Duration::from_secs(600))
        .redirect(crate::mcp::same_origin_redirects())
        .build()
        .map_err(|e| anyhow!("cannot make an HTTP client: {e}"))
}

/// What to tell the harness of `msg`, which was sent and got no answer. A
/// write may have been done all the same, so that is said, with how to look
/// among the tools the server `offered`.
fn without_an_answer(msg: &serde_json::Value, offered: &[ToolInfo], cause: McpError) -> String {
    let params = &msg["params"];
    match params["name"].as_str() {
        Some(name) if msg["method"] == "tools/call" && !mcp::reads_only(offered, name) => {
            let keyed = mcp::has_idempotency_key(&params["arguments"]);
            mcp::unanswered(offered, name, keyed, cause).to_string()
        }
        _ => cause.to_string(),
    }
}

/// `carbon mcp proxy` (ADR-0234 D6, as amended 2026-12-19): an MCP server on
/// stdio for a harness, forwarding each message to the Carbon MCP endpoint
/// `endpoint` with the broker's current token, asked for on each request,
/// so no harness holds the secret. Answers go to stdout one per line; a
/// request the endpoint refuses, or gives no answer to, is answered with a
/// JSON-RPC error.
pub async fn proxy(endpoint: &str, socket: &Path) -> Result<()> {
    use reqwest::header::{ACCEPT, AUTHORIZATION, CONTENT_TYPE, HeaderValue};
    use serde_json::{Value, json};

    let http = proxy_http()?;
    let mut session: Option<String> = None;
    let mut protocol: Option<String> = None;
    // The tools the harness was shown, as the server's answers went by.
    let mut offered: Vec<ToolInfo> = Vec::new();
    let mut stdin = BufReader::new(tokio::io::stdin()).lines();
    let mut stdout = tokio::io::stdout();

    while let Some(line) = stdin.next_line().await? {
        if line.trim().is_empty() {
            continue;
        }
        let Ok(mut msg) = serde_json::from_str::<Value>(&line) else {
            let err = json!({"jsonrpc": "2.0", "id": null, "error": {"code": -32700, "message": "parse error"}});
            stdout.write_all(format!("{err}\n").as_bytes()).await?;
            stdout.flush().await?;
            continue;
        };
        if msg["method"] == "tools/call" {
            if let Some(params) = msg.get_mut("params") {
                crate::mcp::takes_short_answer(params);
            }
        }
        let id = msg.get("id").cloned();
        let is_init = msg.get("method").and_then(Value::as_str) == Some("initialize");
        let mut answers: Vec<Value> = Vec::new();
        let mut failure: Option<String> = None;
        // Why no answer came to a message that was sent.
        let mut lost: Option<McpError> = None;
        // A refused token is asked for again once: the broker may have renewed it.
        for attempt in 0..2 {
            let token = match fetch(socket).await {
                Ok(t) => t,
                Err(e) => {
                    failure = Some(format!("{e:#}"));
                    break;
                }
            };
            let mut auth = HeaderValue::from_str(&format!("Bearer {}", token.expose()))
                .map_err(|_| anyhow!("the token holds characters an HTTP header cannot carry"))?;
            auth.set_sensitive(true);
            let mut req = http
                .post(endpoint)
                .header(CONTENT_TYPE, "application/json")
                .header(ACCEPT, "application/json, text/event-stream")
                .header(AUTHORIZATION, auth)
                .body(msg.to_string());
            if let Some(s) = &session {
                req = req.header("mcp-session-id", s);
            }
            if let Some(p) = &protocol {
                req = req.header("mcp-protocol-version", p);
            }
            let mut resp = match req.send().await {
                Ok(r) => r,
                // Without a connection nothing was sent; past that, the
                // server may have the message.
                Err(e) if e.is_connect() || e.is_builder() => {
                    failure = Some(format!("the Carbon MCP endpoint cannot be reached: {e}"));
                    break;
                }
                Err(e) => {
                    lost = Some(McpError::NoAnswer(e.to_string()));
                    break;
                }
            };
            let status = resp.status();
            if let Some(sid) = resp
                .headers()
                .get("mcp-session-id")
                .and_then(|v| v.to_str().ok())
            {
                session = Some(sid.to_string());
            }
            if status.as_u16() == 401 && attempt == 0 {
                continue;
            }
            if !status.is_success() {
                let body = resp.text().await.unwrap_or_default();
                let refused = McpError::Http {
                    status: status.as_u16(),
                    body: mcp::truncate(body.trim(), 2000),
                };
                if refused.is_no_answer() {
                    lost = Some(refused);
                } else {
                    failure = Some(format!("HTTP {}: {}", status.as_u16(), body.trim()));
                }
                break;
            }
            let ctype = resp
                .headers()
                .get(CONTENT_TYPE)
                .and_then(|v| v.to_str().ok())
                .unwrap_or("")
                .to_ascii_lowercase();
            if ctype.starts_with("text/event-stream") {
                let mut parser = mcp::SseParser::default();
                loop {
                    let chunk = match resp.chunk().await {
                        Ok(chunk) => chunk,
                        Err(e) => {
                            lost = Some(McpError::NoAnswer(e.to_string()));
                            break;
                        }
                    };
                    let done = chunk.is_none();
                    let events = match chunk {
                        Some(c) => parser.feed(&c),
                        None => parser.finish(),
                    };
                    for ev in events {
                        if let Ok(v) = serde_json::from_str::<Value>(&ev.data) {
                            answers.push(v);
                        }
                    }
                    if done {
                        break;
                    }
                }
            } else {
                match resp.text().await {
                    Err(e) => lost = Some(McpError::NoAnswer(e.to_string())),
                    Ok(text) if text.trim().is_empty() => {}
                    Ok(text) => match serde_json::from_str::<Value>(&text) {
                        Ok(Value::Array(batch)) => answers.extend(batch),
                        Ok(v) => answers.push(v),
                        Err(e) => {
                            lost = Some(McpError::Protocol(format!("a message is not JSON ({e})")));
                        }
                    },
                }
            }
            break;
        }
        if is_init {
            protocol = answers
                .iter()
                .find_map(|a| a["result"]["protocolVersion"].as_str().map(str::to_owned))
                .or(protocol);
        }
        if msg["method"] == "tools/list" {
            if msg["params"]["cursor"].is_null() {
                offered.clear();
            }
            let listed = answers
                .iter()
                .filter_map(|a| a["result"]["tools"].as_array());
            offered.extend(listed.flatten().filter_map(ToolInfo::of));
        }
        // A harness waits for the answer to each of its requests, so one the
        // server left out is said as well.
        if let Some(id) = id.as_ref().filter(|_| msg.get("method").is_some()) {
            let is_answered = answers
                .iter()
                .any(|a| a["id"] == *id && (a.get("result").is_some() || a.get("error").is_some()));
            if is_answered {
                lost = None;
            } else if failure.is_none() && lost.is_none() {
                lost = Some(McpError::Protocol(
                    "the answer holds no response to the request".into(),
                ));
            }
        }
        if let Some(cause) = lost {
            failure = Some(without_an_answer(&msg, &offered, cause));
        }
        if let (Some(reason), Some(id)) = (&failure, &id) {
            answers.push(
                json!({"jsonrpc": "2.0", "id": id, "error": {"code": -32000, "message": reason}}),
            );
        } else if let Some(reason) = &failure {
            eprintln!("carbon mcp proxy: {}", crate::output::printable(reason));
        }
        for a in answers {
            let (line, _) = crate::too_long::line(&a);
            stdout.write_all(format!("{line}\n").as_bytes()).await?;
        }
        stdout.flush().await?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    /// zaru ITEM-1875: the proxy's client answers a redirect to another
    /// origin (here another port) as it came, and sends that origin nothing.
    #[tokio::test]
    async fn the_proxy_stays_with_its_endpoint() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicUsize, Ordering};

        let hits = Arc::new(AtomicUsize::new(0));
        let counted = hits.clone();
        let elsewhere = axum::Router::new().route(
            "/api/mcp",
            axum::routing::post(move || async move {
                counted.fetch_add(1, Ordering::SeqCst);
                "{}"
            }),
        );
        let other = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let target = format!("http://{}/api/mcp", other.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(other, elsewhere).await.unwrap() });

        let origin = axum::Router::new().route(
            "/api/mcp",
            axum::routing::post(move || async move {
                (
                    axum::http::StatusCode::TEMPORARY_REDIRECT,
                    [(axum::http::header::LOCATION, target)],
                )
            }),
        );
        let named = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!("http://{}/api/mcp", named.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(named, origin).await.unwrap() });

        let answer = super::proxy_http()
            .unwrap()
            .post(endpoint)
            .body("{}")
            .send()
            .await
            .unwrap();
        assert_eq!(answer.status().as_u16(), 307);
        assert_eq!(hits.load(Ordering::SeqCst), 0);
    }
}
