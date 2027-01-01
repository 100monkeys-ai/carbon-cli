//! An in-process mock MCP server (Streamable HTTP) for the integration tests.
//! No test reaches the network: every server here listens on 127.0.0.1.

#![allow(dead_code)]

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use axum::Router;
use axum::body::Body;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use serde_json::{Value, json};

pub const SESSION: &str = "mock-session-7";
pub const TOKEN: &str = "tok_SECRET_value_123";

/// What a tool handler answers.
pub enum Reply {
    Json(Value),
    Error(String),
    /// A JSON-RPC error: code, message and `data`, as a server's refusal
    /// travels (Carbon Forge maps `forbidden` to -32002, `not_found` to -32003).
    Rpc(i64, String, Value),
    /// An HTTP status and body in place of a JSON-RPC answer, as a proxy in
    /// front of the server gives one when the server does not answer.
    Http(u16, String),
    /// An answer with a rider beside it: a second text item, as Carbon Forge
    /// adds `_working_on` or `schema_changed`.
    Rider(Value, Value),
    /// An answer with a `_meta` of its own, which is for the program and not
    /// for the agent behind it.
    Meta(Value, Value),
}

pub type Handler = Arc<dyn Fn(&str, &Value) -> Reply + Send + Sync>;

/// One request the server received.
#[derive(Debug, Clone)]
pub struct Seen {
    pub method: String,
    pub body: Value,
    pub headers: HashMap<String, String>,
}

#[derive(Clone)]
struct St {
    seen: Arc<Mutex<Vec<Seen>>>,
    tools: Arc<Vec<String>>,
    schemas: Arc<HashMap<String, Value>>,
    marked: Arc<Vec<String>>,
    handler: Handler,
    sse: bool,
    server_version: Option<String>,
    server_info_version: Option<String>,
    blobs: Arc<Mutex<HashMap<String, Vec<u8>>>>,
    accepted: Arc<Vec<String>>,
    revoked: Arc<Mutex<Vec<String>>>,
    limit: Arc<Mutex<usize>>,
    limited: Arc<Mutex<usize>>,
    read_only: Arc<Vec<String>>,
    changes: Changes,
}

/// What a test changes while the server runs, as a deploy or a restart does.
#[derive(Clone, Default)]
pub struct Changes {
    /// Schemas `tools/list` answers in place of the builder's.
    pub schemas: Arc<Mutex<HashMap<String, Value>>>,
    /// Tools listed beside the builder's.
    pub tools: Arc<Mutex<Vec<String>>>,
    /// Tokens, each with a tool the server has not for it.
    pub withheld: Arc<Mutex<Vec<(String, String)>>>,
    /// Sessions the server no longer has; `initialize` opens another.
    pub ended: Arc<Mutex<Vec<String>>>,
    /// The MCP protocol revision the server speaks in place of 2025-06-18.
    pub protocol: Arc<Mutex<Option<String>>>,
    /// How many more calls of a tool find their seat busy, by the tool's name.
    pub busy: Arc<Mutex<HashMap<String, usize>>>,
}

/// What a server says when a call's turn on its seat did not come in time.
pub const SEAT_BUSY: &str = "This seat is busy opening other sessions, and its turn for this one did not come within 10 seconds. Nothing was opened; send the same call again.";

impl Changes {
    /// The next `times` calls of `tool` are refused because the seat is busy
    /// opening other sessions (Carbon SCM R8.12c).
    pub fn seat_is_busy(&self, tool: &str, times: usize) {
        self.busy.lock().unwrap().insert(tool.to_string(), times);
    }

    fn finds_it_busy(&self, tool: &str) -> bool {
        let mut busy = self.busy.lock().unwrap();
        match busy.get_mut(tool) {
            Some(left) if *left > 0 => {
                *left -= 1;
                true
            }
            _ => false,
        }
    }

    pub fn set_schema(&self, tool: &str, schema: Value) {
        self.schemas
            .lock()
            .unwrap()
            .insert(tool.to_string(), schema);
    }

    pub fn add_tool(&self, tool: &str) {
        self.tools.lock().unwrap().push(tool.to_string());
    }

    /// From now on `token` has none of `tools`: they are not listed for it, and
    /// a call of one is answered as a call of a tool that does not exist.
    pub fn withhold(&self, token: &str, tools: &[&str]) {
        let pairs = tools.iter().map(|t| (token.to_string(), t.to_string()));
        self.withheld.lock().unwrap().extend(pairs);
    }

    fn lacks(&self, token: &str, tool: &str) -> bool {
        let withheld = self.withheld.lock().unwrap();
        withheld
            .iter()
            .any(|(who, what)| who == token && what == tool)
    }

    pub fn end_session(&self, session: &str) {
        self.ended.lock().unwrap().push(session.to_string());
    }

    fn protocol(&self) -> String {
        let now = self.protocol.lock().unwrap().clone();
        now.unwrap_or_else(|| "2025-06-18".to_string())
    }

    /// The session `initialize` opens now: [`SESSION`] until one is ended.
    fn session(&self) -> String {
        match self.ended.lock().unwrap().len() {
            0 => SESSION.to_string(),
            n => format!("{SESSION}-{n}"),
        }
    }
}

pub struct Mock {
    pub url: String,
    pub base: String,
    seen: Arc<Mutex<Vec<Seen>>>,
    limited: Arc<Mutex<usize>>,
    blobs: Arc<Mutex<HashMap<String, Vec<u8>>>>,
    pub changes: Changes,
}

pub struct Builder {
    tools: Vec<String>,
    schemas: HashMap<String, Value>,
    marked: Vec<String>,
    sse: bool,
    server_version: Option<String>,
    server_info_version: Option<String>,
    accepted: Vec<String>,
    revoked: Arc<Mutex<Vec<String>>>,
    limit: usize,
    read_only: Vec<String>,
}

impl Default for Builder {
    fn default() -> Self {
        Self {
            tools: Vec::new(),
            schemas: HashMap::new(),
            marked: Vec::new(),
            sse: false,
            server_version: Some(carbon_cli::mcp::MCP_API_VERSION.to_string()),
            // The implementer's own version, which is not the Carbon MCP API's
            // (carbon-scm ADR-0009, Update of 2026-12-20).
            server_info_version: Some("1.0.0".to_string()),
            accepted: Vec::new(),
            revoked: Arc::new(Mutex::new(Vec::new())),
            limit: 0,
            read_only: Vec::new(),
        }
    }
}

impl Builder {
    pub fn tools(mut self, tools: &[&str]) -> Self {
        self.tools = tools.iter().map(|t| t.to_string()).collect();
        self
    }

    /// The `inputSchema` `tools/list` answers for one tool.
    pub fn schema(mut self, tool: &str, schema: Value) -> Self {
        self.schemas.insert(tool.to_string(), schema);
        self
    }

    /// The tools `tools/list` marks as the Carbon MCP API (ADR-0009 D2),
    /// with `_meta["carbon-scm.com/api"]` set to the server's version.
    pub fn marked(mut self, tools: &[&str]) -> Self {
        self.marked = tools.iter().map(|t| t.to_string()).collect();
        self
    }

    /// Bearer tokens the server takes besides `TOKEN`, such as one it minted.
    pub fn accept(mut self, tokens: &[&str]) -> Self {
        self.accepted = tokens.iter().map(|t| t.to_string()).collect();
        self
    }

    /// Tokens the server refuses from now on, as revoked: a handler may add
    /// to the list while the server runs.
    pub fn revoked(mut self, revoked: Arc<Mutex<Vec<String>>>) -> Self {
        self.revoked = revoked;
        self
    }
    /// zaru ITEM-1071: the first `n` tool calls are answered HTTP 429, as
    /// Carbon Forge's per-token rate limit answers them, before the server
    /// sees them.
    pub fn rate_limit(mut self, n: usize) -> Self {
        self.limit = n;
        self
    }

    /// The tools `tools/list` annotates `readOnlyHint: true`.
    pub fn read_only(mut self, tools: &[&str]) -> Self {
        self.read_only = tools.iter().map(|t| t.to_string()).collect();
        self
    }

    pub fn sse(mut self, sse: bool) -> Self {
        self.sse = sse;
        self
    }

    /// The Carbon MCP API version the server implements, which it answers as
    /// `_meta["carbon-scm.com/api"]` on `initialize` and on each SCM tool
    /// (carbon-scm ADR-0009 D2, Update of 2026-12-20); `None` answers no key.
    pub fn server_version(mut self, v: Option<&str>) -> Self {
        self.server_version = v.map(str::to_owned);
        self
    }

    /// The server's own version, its `serverInfo.version`: not the Carbon MCP
    /// API version, whatever it says; `None` answers no version.
    pub fn server_info_version(mut self, v: Option<&str>) -> Self {
        self.server_info_version = v.map(str::to_owned);
        self
    }

    /// Start the server; `make` builds the tool handler from the server's base URL.
    pub async fn start<F>(self, make: F) -> Mock
    where
        F: FnOnce(String, Arc<Mutex<HashMap<String, Vec<u8>>>>) -> Handler,
    {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let base = format!("http://{addr}");
        let blobs = Arc::new(Mutex::new(HashMap::new()));
        let seen = Arc::new(Mutex::new(Vec::new()));
        let limited = Arc::new(Mutex::new(0));
        let changes = Changes::default();
        let st = St {
            seen: seen.clone(),
            tools: Arc::new(self.tools),
            schemas: Arc::new(self.schemas),
            marked: Arc::new(self.marked),
            handler: make(base.clone(), blobs.clone()),
            sse: self.sse,
            server_version: self.server_version,
            server_info_version: self.server_info_version,
            blobs: blobs.clone(),
            accepted: Arc::new(self.accepted),
            revoked: self.revoked,
            limit: Arc::new(Mutex::new(self.limit)),
            limited: limited.clone(),
            read_only: Arc::new(self.read_only),
            changes: changes.clone(),
        };
        let app = Router::new()
            .route("/api/mcp", post(mcp))
            .route("/blob/{sha}", get(blob))
            .with_state(st);
        tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        Mock {
            url: format!("{base}/api/mcp"),
            base,
            seen,
            limited,
            blobs,
            changes,
        }
    }
}

impl Mock {
    pub fn builder() -> Builder {
        Builder::default()
    }

    /// Serve these bytes at `<base>/blob/<key>`; answers the URL.
    pub fn serve_blob(&self, key: &str, bytes: &[u8]) -> String {
        self.blobs
            .lock()
            .unwrap()
            .insert(key.to_string(), bytes.to_vec());
        format!("{}/blob/{key}", self.base)
    }

    /// How many requests were answered HTTP 429.
    pub fn limited(&self) -> usize {
        *self.limited.lock().unwrap()
    }

    pub fn requests(&self) -> Vec<Seen> {
        self.seen.lock().unwrap().clone()
    }

    /// Every tools/call as (tool name, arguments).
    pub fn tool_calls(&self) -> Vec<(String, Value)> {
        self.requests()
            .into_iter()
            .filter(|s| s.method == "tools/call")
            .map(|s| {
                (
                    s.body["params"]["name"].as_str().unwrap_or("").to_string(),
                    s.body["params"]["arguments"].clone(),
                )
            })
            .collect()
    }
}

pub fn serve_blob_into(
    blobs: &Arc<Mutex<HashMap<String, Vec<u8>>>>,
    base: &str,
    key: &str,
    bytes: &[u8],
) -> String {
    blobs
        .lock()
        .unwrap()
        .insert(key.to_string(), bytes.to_vec());
    format!("{base}/blob/{key}")
}

async fn blob(State(st): State<St>, Path(sha): Path<String>) -> Response {
    match st.blobs.lock().unwrap().get(&sha) {
        Some(b) => (StatusCode::OK, b.clone()).into_response(),
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

fn reply(st: &St, msg: Value, extra: Option<(&str, &str)>) -> Response {
    let mut b = Response::builder().status(StatusCode::OK);
    if let Some((k, v)) = extra {
        b = b.header(k, v);
    }
    if st.sse {
        // A comment, an unrelated notification, then the response split over
        // several data lines, as a server may stream it.
        let pretty = serde_json::to_string_pretty(&msg).unwrap();
        let mut body = String::from(
            ": stream open\n\nevent: message\ndata: {\"jsonrpc\":\"2.0\",\"method\":\"notifications/message\",\"params\":{\"level\":\"info\",\"data\":\"hi\"}}\n\nevent: message\n",
        );
        for line in pretty.lines() {
            body.push_str("data: ");
            body.push_str(line);
            body.push('\n');
        }
        body.push('\n');
        b.header(header::CONTENT_TYPE, "text/event-stream")
            .body(Body::from(body))
            .unwrap()
    } else {
        b.header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(msg.to_string()))
            .unwrap()
    }
}

async fn mcp(State(st): State<St>, headers: HeaderMap, body: String) -> Response {
    let msg: Value = match serde_json::from_str(&body) {
        Ok(v) => v,
        Err(_) => return StatusCode::BAD_REQUEST.into_response(),
    };
    let method = msg["method"].as_str().unwrap_or("").to_string();
    if method == "tools/call" {
        let mut left = st.limit.lock().unwrap();
        if *left > 0 {
            *left -= 1;
            *st.limited.lock().unwrap() += 1;
            return (
                StatusCode::TOO_MANY_REQUESTS,
                [(header::CONTENT_TYPE, "application/json")],
                r#"{"jsonrpc":"2.0","id":null,"error":{"code":-32005,"message":"Per-token MCP rate limit exceeded.","data":{"requestId":"r-429","retryAfterSec":1}}}"#,
            )
                .into_response();
        }
    }
    let hdrs: HashMap<String, String> = headers
        .iter()
        .map(|(k, v)| (k.as_str().to_string(), v.to_str().unwrap_or("").to_string()))
        .collect();
    st.seen.lock().unwrap().push(Seen {
        method: method.clone(),
        body: msg.clone(),
        headers: hdrs.clone(),
    });
    let bearer = hdrs
        .get("authorization")
        .and_then(|h| h.strip_prefix("Bearer "))
        .unwrap_or("");
    if (bearer != TOKEN && !st.accepted.iter().any(|t| t == bearer))
        || st.revoked.lock().unwrap().iter().any(|t| t == bearer)
    {
        return (StatusCode::UNAUTHORIZED, "invalid token").into_response();
    }
    let id = msg.get("id").cloned();
    if method == "initialize" {
        let mut server_info = json!({"name": "mock-carbon"});
        if let Some(v) = &st.server_info_version {
            server_info["version"] = json!(v);
        }
        let mut result = json!({
            "protocolVersion": st.changes.protocol(),
            "capabilities": {"tools": {}},
            "serverInfo": server_info,
        });
        if let Some(v) = &st.server_version {
            result["_meta"] = json!({carbon_cli::catalog::API_META_KEY: v});
        }
        let res = json!({"jsonrpc": "2.0", "id": id, "result": result});
        let session = st.changes.session();
        return reply(&st, res, Some(("mcp-session-id", session.as_str())));
    }
    let session = hdrs.get("mcp-session-id").cloned().unwrap_or_default();
    if st.changes.ended.lock().unwrap().contains(&session) {
        // As Carbon Forge answers a session it no longer has.
        return reply(
            &st,
            json!({"jsonrpc": "2.0", "id": id, "error": {"code": -32001, "message": "Session expired."}}),
            None,
        );
    }
    if hdrs
        .get("mcp-protocol-version")
        .is_some_and(|v| *v != st.changes.protocol())
    {
        return reply(
            &st,
            json!({"jsonrpc": "2.0", "id": id, "error": {"code": -32600, "message": "Unsupported protocol version."}}),
            None,
        );
    }
    if session != st.changes.session() {
        return (StatusCode::BAD_REQUEST, "missing session").into_response();
    }
    match method.as_str() {
        "notifications/initialized" => StatusCode::ACCEPTED.into_response(),
        "tools/list" => {
            let mut offered = st.tools.to_vec();
            offered.extend(st.changes.tools.lock().unwrap().iter().cloned());
            offered.retain(|tool| !st.changes.lacks(bearer, tool));
            let half = offered.len() / 2;
            let page2 = msg["params"]["cursor"].as_str() == Some("page-2");
            let (slice, next) = if page2 {
                (&offered[half..], Value::Null)
            } else {
                (&offered[..half], json!("page-2"))
            };
            let changed = st.changes.schemas.lock().unwrap().clone();
            let tools: Vec<Value> = slice
                .iter()
                .map(|t| {
                    let schema = changed
                        .get(t)
                        .or_else(|| st.schemas.get(t))
                        .cloned()
                        .unwrap_or_else(|| json!({"type": "object"}));
                    let mut tool = json!({"name": t, "description": format!("{t} tool"), "inputSchema": schema});
                    if st.read_only.contains(t) {
                        tool["annotations"] = json!({"readOnlyHint": true});
                    }
                    if st.marked.contains(t) {
                        tool["_meta"] = json!({
                            carbon_cli::catalog::API_META_KEY: st.server_version.clone().unwrap_or_default()
                        });
                    }
                    tool
                })
                .collect();
            let mut result = json!({ "tools": tools });
            if !next.is_null() {
                result["nextCursor"] = next;
            }
            reply(
                &st,
                json!({"jsonrpc": "2.0", "id": id, "result": result}),
                None,
            )
        }
        "tools/call" => {
            let name = msg["params"]["name"].as_str().unwrap_or("");
            let args = &msg["params"]["arguments"];
            if st.changes.lacks(bearer, name) {
                let message = format!("Unknown tool: {name}");
                return reply(
                    &st,
                    json!({"jsonrpc": "2.0", "id": id, "error": {"code": -32601, "message": message, "data": {"requestId": "r-404"}}}),
                    None,
                );
            }
            if st.changes.finds_it_busy(name) {
                return reply(
                    &st,
                    json!({"jsonrpc": "2.0", "id": id, "error": {"code": -32005, "message": SEAT_BUSY, "data": {"requestId": "r-busy", "fields": {"seat": "busy"}, "retryAfterSec": 1}}}),
                    None,
                );
            }
            let result = match (st.handler)(name, args) {
                Reply::Json(v) => json!({"content": [{"type": "text", "text": v.to_string()}]}),
                Reply::Rider(v, rider) => json!({"content": [
                    {"type": "text", "text": v.to_string()},
                    {"type": "text", "text": rider.to_string()},
                ]}),
                Reply::Meta(v, meta) => json!({
                    "content": [{"type": "text", "text": v.to_string()}],
                    "_meta": meta,
                }),
                Reply::Error(m) => {
                    json!({"content": [{"type": "text", "text": m}], "isError": true})
                }
                Reply::Rpc(code, message, data) => {
                    return reply(
                        &st,
                        json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": message, "data": data}}),
                        None,
                    );
                }
                Reply::Http(status, body) => {
                    return (StatusCode::from_u16(status).unwrap(), body).into_response();
                }
            };
            reply(
                &st,
                json!({"jsonrpc": "2.0", "id": id, "result": result}),
                None,
            )
        }
        _ => reply(
            &st,
            json!({"jsonrpc": "2.0", "id": id, "error": {"code": -32601, "message": "method not found"}}),
            None,
        ),
    }
}

/// The Carbon tool names the typed commands use.
pub const CARBON_TOOLS: &[&str] = &[
    "cortex.ground",
    "trees.get",
    "trees.grep",
    "trees.materialize",
    "trees.apply_patch",
    "blobs.get",
    "blobs.put",
    "lanes.list",
    "lanes.create",
    "lanes.get",
    "lanes.diff",
    "lanes.conflicts",
    "lanes.approve",
    "lanes.land",
    "lanes.abandon",
    "snapshots.cut",
    "snapshots.get",
    "snapshots.materialize",
    "cuts.notes",
    "cuts.list",
    "archives.render",
    "archives.push",
    "archives.verify",
    "archives.deploy_status",
];

/// A tool handler from a closure.
pub fn handler(f: impl Fn(&str, &Value) -> Reply + Send + Sync + 'static) -> Handler {
    Arc::new(f)
}

/// A handler that echoes its arguments for every tool.
pub fn echo() -> Handler {
    handler(|name, args| Reply::Json(json!({"tool": name, "arguments": args})))
}

/// The files a [`static_site`] serves, by URL path; a test may add to them
/// once it knows the site's base URL.
pub type Files = Arc<Mutex<HashMap<String, Vec<u8>>>>;

/// A static site on 127.0.0.1 serving these paths (`/cli/releases.json`,
/// release assets, catalogs); anything else is 404. Answers its base URL.
pub async fn static_site(files: Files) -> String {
    let app = Router::new().fallback(move |uri: axum::http::Uri| {
        let files = files.clone();
        async move {
            let found = files.lock().unwrap().get(uri.path()).cloned();
            match found {
                Some(b) => (StatusCode::OK, b).into_response(),
                None => StatusCode::NOT_FOUND.into_response(),
            }
        }
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    base
}

/// carbon-scm ADR-0004 (Update 2026-12-19): every command this suite runs
/// with `--json` prints what cli-surface.json declares for it, and the
/// declaration says it is checked (`json_checked`).
pub fn check_json_shape(args: &[String], stdout: &str) {
    use clap::CommandFactory as _;
    if !args.iter().any(|a| a == "--json") {
        return;
    }
    // carbon-scm ITEM-6: with --json, stdout holds one JSON value and
    // nothing else; notes and progress go to stderr.
    let out = match serde_json::from_str::<Value>(stdout) {
        Ok(out) => out,
        Err(e) => panic!(
            "`carbon {}` printed stdout that is not one JSON value ({e}):\n{stdout}",
            args.join(" ")
        ),
    };
    let root = carbon_cli::cli::Cli::command();
    let Some(path) = carbon_cli::surface::command_path(&root, args) else {
        return;
    };
    let Some((spec, checked)) = carbon_cli::surface::output_of(&path) else {
        panic!("`carbon {path}` has no --json declaration in surface::OUTPUTS");
    };
    if let Ok(f) = std::env::var("CARBON_SURFACE_RECORD") {
        use std::io::Write as _;
        let fits = carbon_cli::surface::fits(spec, &out);
        let keys: Vec<String> = out
            .as_object()
            .map(|o| o.keys().cloned().collect())
            .unwrap_or_default();
        let mut file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(f)
            .unwrap();
        writeln!(file, "{path}\t{fits}\t{}", keys.join(",")).unwrap();
        return;
    }
    assert!(
        carbon_cli::surface::fits(spec, &out),
        "`carbon {path} --json` printed {out}, which is not its declared {spec}"
    );
    assert!(
        checked,
        "`carbon {path} --json` is checked by the tests: mark it checked in surface::OUTPUTS"
    );
}
