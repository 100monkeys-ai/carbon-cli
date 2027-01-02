//! A small MCP client over Streamable HTTP.
//!
//! Every request is one JSON-RPC 2.0 message POSTed to the endpoint. The answer
//! is either `application/json` or a `text/event-stream` carrying the response
//! among any number of other server messages. The session runs
//! `initialize` -> `notifications/initialized` -> `tools/list` / `tools/call`,
//! carrying the `Mcp-Session-Id` the server returns, if any. A client that
//! keeps its session ([`McpClient::keeping`]) resumes the one its token opened
//! in an earlier run, and a call is then the `tools/call` alone.

use std::fmt::Write as _;
use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use reqwest::StatusCode;
use reqwest::header::{
    ACCEPT, AUTHORIZATION, CONTENT_TYPE, HeaderMap, HeaderName, HeaderValue, RETRY_AFTER,
};
use serde::Serialize;
use serde_json::{Value, json};
use tokio::sync::OnceCell;

use crate::auth::Token;
use crate::carried::Carried;
use crate::kept::{self, Kept, Store};

/// The MCP protocol revision this client asks for.
pub const PROTOCOL_VERSION: &str = "2025-06-18";
/// Carbon Forge's MCP endpoint, the default server.
pub const DEFAULT_SERVER: &str = "https://carbonforge.dev/api/mcp";

/// The MCP path a bare host is completed with.
pub const MCP_PATH: &str = "/api/mcp";

/// Complete a server as typed into an MCP endpoint URL: a bare host such as
/// `acme.carbonforge.dev` becomes `https://acme.carbonforge.dev/api/mcp`, a URL
/// with no path gets `/api/mcp`, and a trailing slash is dropped. A URL that
/// already has a path is kept as given.
pub fn normalize_server(raw: &str) -> String {
    let t = raw.trim().trim_end_matches('/');
    if t.is_empty() {
        return t.to_string();
    }
    let with_scheme = if t.contains("://") {
        t.to_string()
    } else {
        format!("https://{t}")
    };
    let after_scheme = with_scheme.split_once("://").map_or("", |(_, r)| r);
    if after_scheme.contains('/') {
        with_scheme
    } else {
        format!("{with_scheme}{MCP_PATH}")
    }
}

/// Remembers which version notices were shown, so ADR-0004 D4's "warn once"
/// holds across invocations: one line per server and advertised version in
/// `<cache dir>/carbon/version-notices` (or `$CARBON_CACHE_DIR`). Any failure
/// to read or write the file means "show it": a notice is never lost silently.
mod notices {
    use std::io::Write as _;
    use std::path::PathBuf;

    fn path() -> Option<PathBuf> {
        crate::kept::cache_dir().map(|d| d.join("version-notices"))
    }

    /// True the first time `endpoint` is seen advertising `version`.
    pub fn first_time(endpoint: &str, version: &str) -> bool {
        let Some(path) = path() else { return true };
        let line = format!("{}\t{}", endpoint.trim_end_matches('/'), version);
        if let Ok(text) = std::fs::read_to_string(&path) {
            if text.lines().any(|l| l == line) {
                return false;
            }
        }
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        if let Ok(mut f) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
        {
            let _ = writeln!(f, "{line}");
        }
        true
    }
}
/// The Carbon MCP API version this binary speaks. The CLI's own version is
/// separate (`CARGO_PKG_VERSION`): a CLI release need not change the API, and
/// an API version is not bumped for a CLI change.
pub const MCP_API_VERSION: &str = crate::mcp_api_version!();

/// The MAJORs of the Carbon MCP API whose servers this binary works with
/// (ADR-0004 D4, Update of 2026-12-29): the one of [`MCP_API_VERSION`] and
/// the one beside it, so that people can upgrade before their server moves.
/// `release/api-majors.json` names the same ones for the release index.
/// Taking one away moves the CLI's own MAJOR.
pub const MCP_API_MAJORS: [u64; 2] = [4, 5];

/// The most seconds one command waits out the server's rate limit (HTTP 429)
/// in all (zaru ITEM-1071), and the most it waits for its turn on a busy
/// seat; `0` never waits.
pub const RATE_LIMIT_WAIT_ENV: &str = "CARBON_RATE_LIMIT_WAIT";
/// The bound on waiting out rate limits unless `CARBON_RATE_LIMIT_WAIT` sets one.
pub const RATE_LIMIT_WAIT_DEFAULT_SECS: u64 = 60;

/// How long one command may wait out rate limits in all.
fn rate_limit_budget() -> Duration {
    let secs = std::env::var(RATE_LIMIT_WAIT_ENV)
        .ok()
        .and_then(|v| v.trim().parse::<u64>().ok())
        .map(|s| s.min(3600))
        .unwrap_or(RATE_LIMIT_WAIT_DEFAULT_SECS);
    Duration::from_secs(secs)
}

/// The wait before retry `attempt` (from 0) of a rate-limited request: what
/// the server asked, at least a second, doubled on each retry, at most 30 s.
pub(crate) fn rate_limit_delay(after: Option<u64>, attempt: u32) -> Duration {
    let base = after.unwrap_or(1).max(1);
    Duration::from_secs(base.saturating_mul(1u64 << attempt.min(16)).min(30))
}

/// The seconds a 429 asks to wait: its `Retry-After` header, else the
/// JSON-RPC error's `data.retryAfterSec`, as Carbon Forge answers it.
pub(crate) fn retry_after_of(header: Option<&str>, body: &str) -> Option<u64> {
    header.and_then(|h| h.trim().parse().ok()).or_else(|| {
        serde_json::from_str::<Value>(body)
            .ok()?
            .pointer("/error/data/retryAfterSec")?
            .as_u64()
    })
}

/// Up to a quarter second more, so agents sharing one token do not all
/// retry at the same instant.
fn jitter() -> Duration {
    let n = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.subsec_nanos())
        .unwrap_or(0);
    Duration::from_millis(u64::from(n % 250))
}

/// The turn of a call that opens a session on a seat. The server opens the
/// sessions of one seat one after another and refuses a call whose turn did
/// not come in time; that call opened nothing and may be sent again (Carbon
/// SCM R8.12c).
pub(crate) struct SeatTurn {
    since: std::time::Instant,
}

impl SeatTurn {
    pub(crate) fn begin() -> Self {
        Self {
            since: std::time::Instant::now(),
        }
    }

    /// How long to pause before the call refused with `e` is sent again, which
    /// is said on stderr. None where `e` is another refusal, or the bound on
    /// waiting out rate limits is reached: what the server took to refuse
    /// counts too. The pause is not doubled, since a call that is not sent has
    /// no place in the line.
    pub(crate) fn pause_after(&self, e: &McpError) -> Option<Duration> {
        let pause = rate_limit_delay(Some(e.seat_busy_for()?), 0);
        if self.since.elapsed() + pause > rate_limit_budget() {
            return None;
        }
        eprintln!(
            "carbon: the seat is busy opening other sessions; trying again in {} s",
            pause.as_secs()
        );
        Some(pause + jitter())
    }
}

/// The answer of a call that opens a session on a seat, sent again while the
/// seat is busy, as [`SeatTurn`] has it.
pub(crate) async fn in_its_turn<T, F, A>(mut send: F) -> Result<T, McpError>
where
    F: FnMut() -> A,
    A: Future<Output = Result<T, McpError>>,
{
    let turn = SeatTurn::begin();
    loop {
        let refused = match send().await {
            Ok(answer) => return Ok(answer),
            Err(e) => e,
        };
        match turn.pause_after(&refused) {
            Some(pause) => tokio::time::sleep(pause).await,
            None => return Err(refused),
        }
    }
}

/// Whether a call's arguments carry an `idempotency_key`.
pub(crate) fn has_idempotency_key(arguments: &Value) -> bool {
    arguments["idempotency_key"]
        .as_str()
        .is_some_and(|k| !k.is_empty())
}

/// Whether `tools` lists the tool `readOnlyHint`.
pub(crate) fn reads_only(tools: &[ToolInfo], wire: &str) -> bool {
    tools.iter().any(|t| {
        t.name == wire
            && t.annotations
                .as_ref()
                .is_some_and(|a| a["readOnlyHint"].as_bool() == Some(true))
    })
}

/// The error of a write that got no answer, with what to do next, going by
/// the tools the server `offered`.
pub(crate) fn unanswered(
    offered: &[ToolInfo],
    name: &str,
    keyed: bool,
    cause: McpError,
) -> McpError {
    let next = if keyed {
        "Send it again with the same idempotency_key: if it was done, that answers its result and does nothing twice.".to_string()
    } else {
        match look_with(offered, name) {
            Some(tool) => format!("Look with `carbon call {tool}` before you send it again."),
            None => {
                "Find out on the server whether it was done before you send it again.".to_string()
            }
        }
    };
    McpError::Unanswered {
        tool: name.to_string(),
        cause: Box::new(cause),
        next,
    }
}

/// A reading tool of `tools` that shows whether the write `name` was done:
/// its family's `get`, or `list` for what a write creates.
fn look_with(tools: &[ToolInfo], name: &str) -> Option<String> {
    let dotted = if name.contains('.') {
        name.to_string()
    } else {
        name.replacen('_', ".", 1)
    };
    let (family, act) = dotted.split_once('.')?;
    let get = format!("{family}.get");
    let list = format!("{family}.list");
    let candidates = match (family, act) {
        ("snapshots", "cut") => vec!["cuts.list".to_string()],
        ("archives", _) => vec!["archives.deploy_status".to_string()],
        (_, "create") => vec![list, get],
        _ => vec![get, list],
    };
    candidates.into_iter().find(|c| {
        tools
            .iter()
            .any(|t| t.name == *c || t.name == c.replace('.', "_"))
    })
}

const SESSION_HEADER: &str = "mcp-session-id";
const PROTOCOL_HEADER: &str = "mcp-protocol-version";

#[derive(Debug, thiserror::Error)]
pub enum McpError {
    #[error("HTTP {status} from the server: {body}")]
    Http { status: u16, body: String },
    #[error("could not reach the server: {0}")]
    Transport(String),
    /// The request was sent, and the connection ended before an answer came.
    #[error("no answer came from the server: {0}")]
    NoAnswer(String),
    /// A write that got no answer. The server may have done it, so carbon does
    /// not send it again; `next` says how to find out.
    #[error(
        "{tool}: {cause}. The server may have done it all the same, so carbon did not send it again. {next}"
    )]
    Unanswered {
        tool: String,
        cause: Box<McpError>,
        next: String,
    },
    #[error("the server answered something that is not MCP: {0}")]
    Protocol(String),
    #[error("JSON-RPC error {code}: {message}")]
    Rpc {
        code: i64,
        message: String,
        data: Option<Value>,
    },
    #[error("{tool}: {message}")]
    Tool {
        tool: String,
        message: String,
        result: Value,
    },
    /// The server answered a notice to every caller in place of the tool's
    /// result, marked `notice_instead_of_result: true`, and ran nothing
    /// (Carbon Forge, zaru ITEM-1814). It is no answer of the tool's, so no
    /// command reads it as one.
    #[error("{tool} was not carried out: the server answered a notice in place of its result")]
    Held {
        tool: String,
        notice: Value,
        /// The notice as the server wrote it, its first words first.
        said: String,
    },
    #[error(
        "the server does not offer the tool `{0}` (checked against its tools/list); `carbon tools` lists what it offers"
    )]
    UnknownTool(String),
    /// A server of another Carbon MCP API MAJOR (ADR-0004 D4). The command
    /// line reports it as [`crate::release::Refusal`], which names the release
    /// that speaks the server's MAJOR.
    #[error(
        "the server speaks Carbon MCP API {server}, a different major version from this carbon ({client}); `carbon upgrade` installs a carbon that speaks it. At your own risk, --ignore-version proceeds anyway"
    )]
    Incompatible { server: String, client: String },
    /// The server refused the token of a kept session, and no other could be
    /// had: the sentence that says why.
    #[error("{0}")]
    NotRenewed(String),
}

/// The server's refusal of a workspace the caller cannot act in. It is the
/// same sentence whether the bearer is no member or the token's reach leaves
/// the workspace out, so that a refusal never says which.
const NOT_A_MEMBER: &str = "You are not a member of that workspace.";

impl McpError {
    /// True when the server refused the workspace the call named: the
    /// credential's permissions do not reach it.
    pub fn is_out_of_reach(&self) -> bool {
        match self {
            McpError::Rpc { message, .. } | McpError::Tool { message, .. } => {
                message.contains(NOT_A_MEMBER)
            }
            _ => false,
        }
    }

    /// True when a request that was sent got no answer of the server's own,
    /// so that whether it was done is not known.
    pub(crate) fn is_no_answer(&self) -> bool {
        matches!(
            self,
            McpError::NoAnswer(_)
                | McpError::Protocol(_)
                | McpError::Http {
                    status: 408 | 500..=599,
                    ..
                }
        )
    }

    /// The seconds to wait, where the server refused to open a session because
    /// the seat is busy opening others (Carbon SCM R8.12c); None for another
    /// error.
    pub(crate) fn seat_busy_for(&self) -> Option<u64> {
        let McpError::Rpc {
            code: -32005,
            data: Some(data),
            ..
        } = self
        else {
            return None;
        };
        let is_busy = data["fields"]["seat"] == "busy";
        is_busy.then(|| data["retryAfterSec"].as_u64().unwrap_or(1))
    }

    /// True when the server refused the credentials.
    pub fn is_auth(&self) -> bool {
        matches!(
            self,
            McpError::Http {
                status: 401 | 403,
                ..
            }
        )
    }

    /// True when the server did not take the token at all: a new one may be
    /// taken. One it knows and refuses the call to (403) stays refused.
    pub fn is_token_refused(&self) -> bool {
        matches!(self, McpError::Http { status: 401, .. })
    }

    /// What the server said when it refused a call because the session has not
    /// acknowledged a notice (Carbon Forge ADR-0225); None for another error.
    pub fn notice_refusal(&self) -> Option<&str> {
        match self {
            McpError::Rpc {
                message,
                data: Some(data),
                ..
            } if data["fields"]["notices"] == "unacknowledged" => Some(message),
            _ => None,
        }
    }

    /// True when the server no longer knows the session the request named, or
    /// no longer speaks the protocol revision it was opened in. It says so
    /// before it reads the request, so the request may be sent again.
    pub fn is_session_gone(&self) -> bool {
        match self {
            McpError::Http { status, .. } => *status == 404,
            McpError::Rpc { message, .. } => {
                message.starts_with(SESSION_EXPIRED) || message.starts_with(PROTOCOL_CHANGED)
            }
            _ => false,
        }
    }

    /// The tool the server has not for the caller, where a call of `tool` failed
    /// for that. A server says the same of one that does not exist and of one
    /// the caller's token leaves out.
    pub fn lacks<'a>(&'a self, tool: &'a str) -> Option<&'a str> {
        match self {
            McpError::UnknownTool(name) => Some(name),
            McpError::Rpc {
                code: METHOD_NOT_FOUND,
                ..
            } => Some(tool),
            _ => None,
        }
    }

    /// True when the server refused a call's arguments, so that nothing ran.
    pub fn refuses_arguments(&self) -> bool {
        matches!(
            self,
            McpError::Rpc {
                code: INVALID_PARAMS,
                ..
            }
        )
    }
}

/// The JSON-RPC code of a tool the server has not for the caller.
const METHOD_NOT_FOUND: i64 = -32601;
/// The key under which Carbon Forge puts the notices that wait for the session,
/// and the call that clears them, into each answer (ADR-0225).
pub const WAITING_NOTICES: &str = "_notices_actionable";

/// The JSON-RPC code of arguments the tool's schema does not take.
const INVALID_PARAMS: i64 = -32602;
/// How Carbon Forge answers a session it no longer has.
const SESSION_EXPIRED: &str = "Session expired";
/// How Carbon Forge answers a protocol revision it no longer speaks.
const PROTOCOL_CHANGED: &str = "Unsupported protocol version";

/// The key of a call's `_meta` that says how its caller takes a long answer
/// (carbon-scm ADR-0030 D1).
const ANSWERS: &str = "carbon-scm.com/answers";

/// Says in the `params` of an agent's tool call that a short answer is
/// understood, unless they already say how a long one is taken.
pub(crate) fn takes_short_answer(params: &mut Value) {
    let Some(params) = params.as_object_mut() else {
        return;
    };
    let meta = params.entry("_meta").or_insert_with(|| json!({}));
    if let Some(meta) = meta.as_object_mut() {
        meta.entry(ANSWERS).or_insert_with(|| json!("short"));
    }
}

/// True when the answer to a call says the tool's schema is not the one this
/// session was shown (`schema_changed`, Carbon Forge ADR-0241 D4), or refuses
/// the arguments, which may be the same thing said another way.
pub(crate) fn says_schema_changed(answer: &Result<Value, McpError>) -> bool {
    let named = |v: &Value| v.get("schema_changed").is_some();
    match answer {
        Ok(result) => tool_result_riders(result)
            .iter()
            .any(|text| serde_json::from_str::<Value>(text).is_ok_and(|v| named(&v))),
        Err(e @ McpError::Rpc { data, .. }) => {
            e.refuses_arguments() || data.as_ref().is_some_and(named)
        }
        Err(_) => false,
    }
}

/// A tool as `tools/list` describes it.
#[derive(Debug, Clone, Serialize)]
pub struct ToolInfo {
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(rename = "inputSchema", skip_serializing_if = "Option::is_none")]
    pub input_schema: Option<Value>,
    /// Its MCP `annotations`; `readOnlyHint` says a call may be repeated.
    #[serde(skip)]
    pub annotations: Option<Value>,
}

impl ToolInfo {
    /// One item of `tools/list`; None for one with no name.
    pub(crate) fn of(t: &Value) -> Option<Self> {
        Some(Self {
            name: t.get("name").and_then(Value::as_str)?.to_string(),
            description: t
                .get("description")
                .and_then(Value::as_str)
                .map(str::to_owned),
            input_schema: t.get("inputSchema").cloned(),
            annotations: t.get("annotations").cloned(),
        })
    }
}

/// The tools a client goes by, and whether it asked the server for them in
/// this run or read the list its session was shown in an earlier one.
#[derive(Clone)]
struct Listed {
    tools: Arc<Vec<ToolInfo>>,
    live: bool,
}

/// Gets a token in place of the one the server refused.
pub type Renew = Box<dyn Fn(Token) -> Pin<Box<dyn Future<Output = Result<Token, McpError>>>>>;

/// How this client's Carbon MCP API version relates to the server's.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum Compat {
    /// The server advertises exactly this client's version.
    Equal { server: String },
    /// A major version this client accepts; the server is newer.
    ServerNewer { server: String },
    /// A major version this client accepts; the server is older.
    ServerOlder { server: String },
    /// A major version this client does not accept.
    MajorMismatch { server: String },
    /// The `initialize` result's `_meta["carbon-scm.com/api"]` is absent or
    /// not a semantic version.
    NotAdvertised { server: Option<String> },
}

/// Parse `MAJOR.MINOR.PATCH`, with an optional leading `v` and any
/// pre-release or build suffix ignored.
pub fn parse_semver(raw: &str) -> Option<(u64, u64, u64)> {
    let s = raw.trim();
    let s = s.strip_prefix('v').unwrap_or(s);
    let core = s.split(['-', '+']).next()?;
    let mut parts = core.split('.');
    let major = parts.next()?.parse().ok()?;
    let minor = parts.next()?.parse().ok()?;
    let patch = parts.next()?.parse().ok()?;
    if parts.next().is_some() {
        return None;
    }
    Some((major, minor, patch))
}

/// Compare what a server advertises with this carbon's Carbon MCP API version
/// and the MAJORs it accepts.
pub fn compat_here(server: Option<&str>) -> Compat {
    compat(MCP_API_VERSION, &MCP_API_MAJORS, server)
}

/// Compare a client's Carbon MCP API version, and the MAJORs it accepts, with
/// what a server advertises.
pub fn compat(client: &str, majors: &[u64], server: Option<&str>) -> Compat {
    let Some(server_raw) = server else {
        return Compat::NotAdvertised { server: None };
    };
    let (Some(c), Some(s)) = (parse_semver(client), parse_semver(server_raw)) else {
        return Compat::NotAdvertised {
            server: Some(server_raw.to_string()),
        };
    };
    let server = server_raw.to_string();
    if !majors.contains(&s.0) {
        Compat::MajorMismatch { server }
    } else if s == c {
        Compat::Equal { server }
    } else if s > c {
        Compat::ServerNewer { server }
    } else {
        Compat::ServerOlder { server }
    }
}

/// The one-line warning a compatibility verdict prints, if any.
pub fn compat_warning(verdict: &Compat, client: &str) -> Option<String> {
    match verdict {
        Compat::Equal { .. } | Compat::MajorMismatch { .. } => None,
        Compat::ServerNewer { server } => Some(format!(
            "warning: the server speaks Carbon MCP API {server}; this carbon is {client}. `carbon upgrade` installs the newest carbon that speaks Carbon MCP API {major}.x",
            major = parse_semver(server).map_or(0, |v| v.0)
        )),
        Compat::ServerOlder { server } => Some(format!(
            "warning: the server speaks Carbon MCP API {server}, older than this carbon ({client}); typed commands still check the server's tools/list"
        )),
        Compat::NotAdvertised { server } => Some(match server {
            Some(v) => format!(
                "warning: the server does not advertise a Carbon MCP API version (its initialize _meta[\"carbon-scm.com/api\"] is {v:?}); proceeding"
            ),
            None => "warning: the server does not advertise a Carbon MCP API version (no _meta[\"carbon-scm.com/api\"] on its initialize answer); proceeding".to_string(),
        }),
    }
}

/// How to reach a server.
#[derive(Debug, Clone)]
pub struct ClientOptions {
    pub endpoint: String,
    pub token: Option<Token>,
    /// Print each request and response to stderr, with secrets redacted.
    pub debug: bool,
    /// Proceed even when the server's Carbon MCP API major version differs.
    pub ignore_version: bool,
}

pub struct McpClient {
    http: reqwest::Client,
    opts: ClientOptions,
    /// The token requests carry: `opts.token`, or the one got in its place.
    token: Mutex<Option<Token>>,
    session_id: Mutex<Option<String>>,
    protocol_version: Mutex<Option<String>>,
    next_id: AtomicU64,
    init: OnceCell<Value>,
    tools: Mutex<Option<Listed>>,
    /// Held while the server is asked for its tools, so it is asked once.
    listing: tokio::sync::Mutex<()>,
    /// The cache directory and the caller the session is kept for.
    keep: Option<(PathBuf, String)>,
    /// What is kept of the session in use.
    kept: Mutex<Option<Kept>>,
    /// The session in use was opened by an earlier run.
    resumed: AtomicBool,
    renew: Option<Renew>,
    /// The last rider shown on stderr, so a paged read shows it once.
    last_rider: Mutex<Option<String>>,
    /// The riders kept for [`McpClient::take_riders`], in place of stderr.
    riders: Option<Mutex<Vec<String>>>,
    /// The [`WAITING_NOTICES`] of the newest answer, held where riders are.
    waiting: Mutex<Option<Value>>,
    /// What goes into the `_meta` of each tool call.
    carried: Mutex<Carried>,
}

/// zaru ITEM-1875: a redirect is followed only within the origin the person
/// named. On a 307 or 308 the body (a tool call's arguments) is sent again,
/// so a hop to another host is answered as the server's failure rather than
/// followed (as zaru ITEM-1692 for zaru-cli). Every client that sends a
/// server a call or a sign-in follows this one rule.
pub(crate) fn same_origin_redirects() -> reqwest::redirect::Policy {
    reqwest::redirect::Policy::custom(|attempt| {
        let same_origin = attempt
            .previous()
            .first()
            .is_some_and(|first| first.origin() == attempt.url().origin());
        if attempt.previous().len() >= 10 {
            attempt.error("too many redirects")
        } else if same_origin {
            attempt.follow()
        } else {
            attempt.stop()
        }
    })
}

impl McpClient {
    pub fn new(opts: ClientOptions) -> Result<Self, McpError> {
        let http = reqwest::Client::builder()
            .user_agent(concat!("carbon/", env!("CARGO_PKG_VERSION")))
            .connect_timeout(Duration::from_secs(15))
            .timeout(Duration::from_secs(600))
            .redirect(same_origin_redirects())
            .build()
            .map_err(|e| McpError::Transport(e.to_string()))?;
        Ok(Self {
            http,
            token: Mutex::new(opts.token.clone()),
            opts,
            session_id: Mutex::new(None),
            protocol_version: Mutex::new(None),
            next_id: AtomicU64::new(1),
            init: OnceCell::new(),
            tools: Mutex::new(None),
            listing: tokio::sync::Mutex::new(()),
            keep: None,
            kept: Mutex::new(None),
            resumed: AtomicBool::new(false),
            renew: None,
            last_rider: Mutex::new(None),
            riders: None,
            waiting: Mutex::new(None),
            carried: Mutex::default(),
        })
    }

    /// Keep this client's session under `dir` for the next run of the same
    /// token, and resume the one it opened before. `caller` names who presents
    /// the token (a profile and its session): another caller resumes nothing.
    /// A client without a token keeps nothing.
    pub fn keeping(mut self, dir: PathBuf, caller: String) -> Self {
        self.keep = Some((dir, caller));
        self
    }

    /// Get a token with `renew` when the server refuses the one a resumed
    /// session was opened with. A new session's `initialize` finds that out
    /// before any call; a resumed one learns it from the call itself, which
    /// the server refused before it ran.
    pub fn renewing(mut self, renew: Renew) -> Self {
        self.renew = Some(renew);
        self
    }

    /// Keep the riders for [`McpClient::take_riders`] rather than write them
    /// to stderr, where an agent behind a harness never sees them.
    pub fn holding_riders(mut self) -> Self {
        self.riders = Some(Mutex::default());
        self
    }

    /// Puts what `carried` has beside each tool call from here on.
    pub fn carry(&self, carried: Carried) {
        *self.carried.lock().expect("carried lock") = carried;
    }

    /// Shows the riders of an answer [`Self::forward`] gave, or holds them, for
    /// a program that keeps that answer to itself. Holds its waiting notices too.
    pub fn keep_riders(&self, answer: &Value) {
        for rider in tool_result_riders(answer) {
            self.show_rider(rider);
        }
        if let Ok(answer) = parse_tool_result("", answer.clone()) {
            self.keep_waiting(&answer);
        }
    }

    /// Holds the notices that wait as of `answer`, where riders are held.
    fn keep_waiting(&self, answer: &Value) {
        if self.riders.is_some() && answer.is_object() {
            let waiting = answer.get(WAITING_NOTICES).filter(|n| !n.is_null());
            *self.waiting.lock().expect("waiting lock") = waiting.cloned();
        }
    }

    /// The riders held since the last call of this, each once.
    pub fn take_riders(&self) -> Vec<String> {
        let held = self.riders.as_ref();
        held.map_or_else(Vec::new, |riders| {
            std::mem::take(&mut *riders.lock().expect("riders lock"))
        })
    }

    /// The notices that waited as of the newest answer, once: for a program
    /// that builds an answer of its own from the server's.
    pub fn take_waiting_notices(&self) -> Option<Value> {
        self.waiting.lock().expect("waiting lock").take()
    }

    /// Whether an earlier run left this token a session to resume.
    pub fn has_kept_session(&self) -> bool {
        self.store().is_some_and(|s| s.load().is_some())
    }

    fn token(&self) -> Option<Token> {
        self.token.lock().expect("token lock").clone()
    }

    fn store(&self) -> Option<Store> {
        let (dir, caller) = self.keep.as_ref()?;
        let token = self.token()?;
        Some(Store::new(dir, &self.opts.endpoint, caller, &token))
    }

    fn is_resumed(&self) -> bool {
        self.resumed.load(Ordering::Relaxed)
    }

    pub fn endpoint(&self) -> &str {
        &self.opts.endpoint
    }

    pub fn session_id(&self) -> Option<String> {
        self.session_id.lock().expect("session lock").clone()
    }

    /// The `initialize` result: protocol version, capabilities, serverInfo.
    /// Always the server's own answer, asked once in a run: it opens a new
    /// session even where one is kept. Checks the server's Carbon MCP API
    /// version.
    pub async fn initialize(&self) -> Result<&Value, McpError> {
        self.init.get_or_try_init(|| self.handshake()).await
    }

    /// Open a session: `initialize`, the version check, `initialized`.
    async fn handshake(&self) -> Result<Value, McpError> {
        self.resumed.store(false, Ordering::Relaxed);
        *self.session_id.lock().expect("session lock") = None;
        *self.protocol_version.lock().expect("protocol lock") = None;
        let params = json!({
            "protocolVersion": PROTOCOL_VERSION,
            "capabilities": {},
            "clientInfo": {"name": "carbon", "version": env!("CARGO_PKG_VERSION")},
        });
        let result = self.send("initialize", &params).await?;
        if let Some(v) = result.get("protocolVersion").and_then(Value::as_str) {
            *self.protocol_version.lock().expect("protocol lock") = Some(v.to_string());
        }
        let api = server_api_version(&result).map(str::to_owned);
        self.check_version(api.as_deref())?;
        self.notify("notifications/initialized", None).await?;
        self.keep_session(api);
        Ok(result)
    }

    /// Refuse a server of a MAJOR this carbon does not accept unless
    /// `--ignore-version`, and warn of any other difference (ADR-0004 D4).
    fn check_version(&self, server: Option<&str>) -> Result<(), McpError> {
        let verdict = compat_here(server);
        if let Compat::MajorMismatch { server } = &verdict {
            if !self.opts.ignore_version {
                return Err(McpError::Incompatible {
                    server: server.clone(),
                    client: MCP_API_VERSION.to_string(),
                });
            }
            eprintln!(
                "warning: the server speaks Carbon MCP API {server}, a different major version from this carbon ({MCP_API_VERSION}); proceeding because of --ignore-version"
            );
        } else if let Some(w) = compat_warning(&verdict, MCP_API_VERSION) {
            // ADR-0004 D4 "warn once": once per server and advertised
            // version, not on every invocation; --debug always shows it.
            let key = server.unwrap_or("-");
            if self.opts.debug || notices::first_time(&self.opts.endpoint, key) {
                eprintln!("{}", crate::output::printable(&w));
            }
        }
        Ok(())
    }

    /// A session to call in: the one in use, else the kept one, else a new one.
    async fn ready(&self) -> Result<(), McpError> {
        if self.init.initialized() || self.is_resumed() || self.resume()? {
            return Ok(());
        }
        self.initialize().await.map(|_| ())
    }

    /// Take up the session an earlier run of this token kept, with the tool
    /// list it was shown while that is fresh; answers whether there was one.
    fn resume(&self) -> Result<bool, McpError> {
        let Some((store, kept)) = self.store().and_then(|s| s.load().map(|k| (s, k))) else {
            return Ok(false);
        };
        self.check_version(kept.api.as_deref())?;
        let age = crate::oauth::now() - kept.listed_at;
        let tools = kept
            .tools
            .as_deref()
            .filter(|_| (0..kept::TOOLS_FRESH_SECS).contains(&age))
            .and_then(|sha256| store.load_tools(sha256));
        if let Some(tools) = tools {
            *self.tools.lock().expect("tools lock") = Some(Listed {
                tools: Arc::new(tools.iter().filter_map(ToolInfo::of).collect()),
                live: false,
            });
        }
        *self.session_id.lock().expect("session lock") = Some(kept.session.clone());
        *self.protocol_version.lock().expect("protocol lock") = kept.protocol.clone();
        *self.kept.lock().expect("kept lock") = Some(kept);
        self.resumed.store(true, Ordering::Relaxed);
        Ok(true)
    }

    /// Leave the session in use for a new one.
    async fn start_over(&self) -> Result<(), McpError> {
        let result = self.handshake().await?;
        let _ = self.init.set(result);
        Ok(())
    }

    /// Keep the session just opened. One of another MAJOR, used at the
    /// caller's own risk, is not kept: every run says so again.
    fn keep_session(&self, api: Option<String>) {
        let mismatch = matches!(compat_here(api.as_deref()), Compat::MajorMismatch { .. });
        let kept = match self.session_id() {
            Some(session) if !mismatch => Some(Kept {
                session,
                protocol: self.protocol_version.lock().expect("protocol lock").clone(),
                api,
                tools: None,
                listed_at: 0,
            }),
            _ => None,
        };
        if let (Some(store), Some(kept)) = (self.store(), &kept) {
            store.save(kept);
        }
        *self.kept.lock().expect("kept lock") = kept;
    }

    /// Record what the session was last shown: `tools`, or nothing known.
    fn keep_tools(&self, tools: Option<&[Value]>) {
        let Some(store) = self.store() else { return };
        let mut kept = self.kept.lock().expect("kept lock");
        let Some(kept) = kept.as_mut() else { return };
        kept.tools = tools.and_then(|t| store.save_tools(t));
        kept.listed_at = crate::oauth::now();
        store.save(kept);
    }

    /// The tool list may be out of date: the next one to need it asks.
    fn drop_tools(&self) {
        *self.tools.lock().expect("tools lock") = None;
        self.keep_tools(None);
    }

    /// What an error of a request leaves to do. A session the server no
    /// longer has is replaced by a new one, and a token it refuses in a
    /// resumed session by the one [`Renew`] gets. Answers whether to send the
    /// request again; the server refused it unread in both cases.
    async fn recover(&self, e: &McpError) -> Result<bool, McpError> {
        let gone = e.is_session_gone() && self.session_id().is_some();
        let refused = e.is_auth() && self.is_resumed();
        if !gone && !refused {
            return Ok(false);
        }
        if let Some(store) = self.store() {
            store.forget();
        }
        if refused {
            let (Some(renew), Some(token)) = (&self.renew, self.token()) else {
                return Ok(false);
            };
            let fresh = renew(token).await?;
            *self.token.lock().expect("token lock") = Some(fresh);
        }
        self.start_over().await?;
        Ok(true)
    }

    /// The Carbon MCP API version the server implements (`server_api_version`) and the verdict.
    pub async fn version_check(&self) -> Result<(Option<String>, Compat), McpError> {
        let init = self.initialize().await?;
        let server = server_api_version(init).map(str::to_owned);
        let verdict = compat_here(server.as_deref());
        Ok((server, verdict))
    }

    /// Every tool the server lists now, following `nextCursor`; asked once in
    /// a run, and never answered from what an earlier run kept.
    pub async fn list_tools(&self) -> Result<Arc<Vec<ToolInfo>>, McpError> {
        let _one = self.listing.lock().await;
        if let Some(l) = self.listed().filter(|l| l.live) {
            return Ok(l.tools);
        }
        self.ready().await?;
        // From here the server holds this session to the list it answers now,
        // so an older one is not kept for it, whatever becomes of this run.
        self.keep_tools(None);
        let mut raw = self.pages("tools/list", "tools").await?;
        if self.is_resumed() && self.serves_another_api(&raw) {
            // The server took up another Carbon MCP API version after the
            // session was opened: check it as a new session does.
            self.start_over().await?;
            raw = self.pages("tools/list", "tools").await?;
        }
        self.keep_tools(Some(&raw));
        let tools = Arc::new(raw.iter().filter_map(ToolInfo::of).collect::<Vec<_>>());
        *self.tools.lock().expect("tools lock") = Some(Listed {
            tools: tools.clone(),
            live: true,
        });
        Ok(tools)
    }

    fn listed(&self) -> Option<Listed> {
        self.tools.lock().expect("tools lock").clone()
    }

    /// Whether the tools this client goes by were asked for in this run.
    pub fn lists_live(&self) -> bool {
        self.listed().is_some_and(|l| l.live)
    }

    /// Whether a listed tool is marked with another Carbon MCP API version
    /// than the session's `initialize` advertised.
    fn serves_another_api(&self, tools: &[Value]) -> bool {
        let kept = self.kept.lock().expect("kept lock");
        let opened = kept.as_ref().and_then(|k| k.api.as_deref());
        tools
            .iter()
            .filter_map(server_api_version)
            .any(|v| Some(v) != opened)
    }

    /// What `find` finds in the tool list. A kept list answers only what it
    /// holds: where it finds nothing the server is asked, so a tool or an
    /// argument that is new is never reported missing.
    pub async fn find_in_tools<T>(
        &self,
        find: impl Fn(&[ToolInfo]) -> Option<T>,
    ) -> Result<Option<T>, McpError> {
        self.ready().await?;
        if let Some(found) = self.listed().and_then(|l| find(&l.tools)) {
            return Ok(Some(found));
        }
        Ok(find(&self.list_tools().await?))
    }

    /// Every item a paginated list method answers (`tools/list`,
    /// `resources/list`, `resources/templates/list`, `prompts/list`),
    /// following `nextCursor`, exactly as the server sent each item.
    pub async fn list_all(&self, method: &str, key: &str) -> Result<Vec<Value>, McpError> {
        self.initialize().await?;
        self.pages(method, key).await
    }

    async fn pages(&self, method: &str, key: &str) -> Result<Vec<Value>, McpError> {
        let mut out = Vec::new();
        let mut cursor: Option<String> = None;
        for _ in 0..1000 {
            let params = match &cursor {
                Some(c) => json!({ "cursor": c }),
                None => json!({}),
            };
            let result = self.request(method, params).await?;
            let list = result
                .get(key)
                .and_then(Value::as_array)
                .ok_or_else(|| McpError::Protocol(format!("{method} answered no `{key}` array")))?;
            out.extend(list.iter().cloned());
            cursor = result
                .get("nextCursor")
                .and_then(Value::as_str)
                .filter(|c| !c.is_empty())
                .map(str::to_owned);
            if cursor.is_none() {
                return Ok(out);
            }
        }
        Err(McpError::Protocol(format!("{method} did not stop paging")))
    }

    /// What a catalog is captured from (ADR-0004 D6): `initialize`, then
    /// every tool `tools/list` answers. `catalog::build` keeps the tools the
    /// server marks as the Carbon MCP API (ADR-0009 D2).
    pub async fn capture_catalog(&self) -> Result<crate::catalog::Captured, McpError> {
        let init = self.initialize().await?.clone();
        let tools = self.list_all("tools/list", "tools").await?;
        Ok(crate::catalog::Captured { init, tools })
    }

    /// The name the server lists for a tool: the dotted name itself, or its
    /// underscored form (`trees.get` / `trees_get`), whichever the server offers.
    pub async fn resolve_tool(&self, name: &str) -> Result<String, McpError> {
        let candidates = [
            name.to_string(),
            name.replace('.', "_"),
            name.replacen('_', ".", 1),
        ];
        self.find_in_tools(|tools| {
            candidates
                .iter()
                .find(|c| tools.iter().any(|t| t.name == **c))
                .cloned()
        })
        .await?
        .ok_or_else(|| McpError::UnknownTool(name.to_string()))
    }

    /// Call a tool by name, after checking that the server offers it.
    /// Answers the tool's result as JSON.
    pub async fn call_tool(&self, name: &str, arguments: Value) -> Result<Value, McpError> {
        let wire = self.resolve_tool(name).await?;
        let keyed = has_idempotency_key(&arguments);
        let result = self
            .request(
                "tools/call",
                json!({ "name": wire, "arguments": arguments }),
            )
            .await;
        if says_schema_changed(&result) {
            self.drop_tools();
        }
        let result = result.map_err(|e| {
            if e.is_no_answer() && !self.reads_only(&wire) {
                self.unanswered(name, keyed, e)
            } else {
                e
            }
        })?;
        for rider in tool_result_riders(&result) {
            self.show_rider(rider);
        }
        let answer = parse_tool_result(name, result)?;
        self.keep_waiting(&answer);
        Ok(answer)
    }

    /// Call a tool and answer what the server sent as it came, the texts it
    /// adds to an answer included, for a program that hands them on.
    pub async fn forward(&self, name: &str, arguments: Value) -> Result<Value, McpError> {
        let params = json!({ "name": name, "arguments": arguments });
        self.hand_on(name, params).await
    }

    /// The same for a call whose answer an agent reads: the server may answer
    /// it short.
    pub async fn forward_for_agent(
        &self,
        name: &str,
        arguments: Value,
    ) -> Result<Value, McpError> {
        let mut params = json!({ "name": name, "arguments": arguments });
        takes_short_answer(&mut params);
        self.hand_on(name, params).await
    }

    async fn hand_on(&self, name: &str, params: Value) -> Result<Value, McpError> {
        let keyed = has_idempotency_key(&params["arguments"]);
        self.request("tools/call", params).await.map_err(|e| {
            if e.is_no_answer() {
                self.unanswered(name, keyed, e)
            } else {
                e
            }
        })
    }

    /// Whether the server lists the tool `readOnlyHint`.
    fn reads_only(&self, wire: &str) -> bool {
        self.listed().is_some_and(|l| reads_only(&l.tools, wire))
    }

    /// The error of a write that got no answer, with what to do next.
    fn unanswered(&self, name: &str, keyed: bool, cause: McpError) -> McpError {
        let tools = self.listed().map(|l| l.tools).unwrap_or_default();
        unanswered(&tools, name, keyed, cause)
    }

    /// A rider on a reply, such as a seat's working set (Carbon Forge
    /// ADR-0238 D4), is for the agent to see: a `carbon:` note on stderr, so
    /// stdout, and `--json`, stay the one document the tool answered. The
    /// same rider again, as on each page of one read, is shown once.
    fn show_rider(&self, rider: &str) {
        if let Some(held) = &self.riders {
            let mut held = held.lock().expect("riders lock");
            if !held.iter().any(|r| r == rider) {
                held.push(rider.to_string());
            }
            return;
        }
        let mut last = self.last_rider.lock().expect("rider lock");
        if last.as_deref() != Some(rider) {
            eprintln!("carbon: {}", crate::output::printable(rider));
            *last = Some(rider.to_string());
        }
    }

    /// One JSON-RPC request; answers its `result`. One the server refused
    /// because it no longer has the session is sent again in a new one.
    pub async fn request(&self, method: &str, mut params: Value) -> Result<Value, McpError> {
        if method == "tools/call" {
            let carried = self.carried.lock().expect("carried lock").clone();
            for (name, value) in carried.beside(&params) {
                params["_meta"][name] = value;
            }
        }
        let answer = self.send(method, &params).await;
        if let Err(e) = &answer {
            if self.recover(e).await? {
                return self.send(method, &params).await;
            }
        }
        answer
    }

    async fn send(&self, method: &str, params: &Value) -> Result<Value, McpError> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let body = json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params});
        let repeatable = self.repeatable(method, &body["params"]);
        let msg = self
            .post(&body, Some(id), repeatable)
            .await?
            .ok_or_else(|| McpError::Protocol(format!("no response to request {id} ({method})")))?;
        rpc_result(msg)
    }

    /// One JSON-RPC notification.
    pub async fn notify(&self, method: &str, params: Option<Value>) -> Result<(), McpError> {
        let mut body = json!({"jsonrpc": "2.0", "method": method});
        if let Some(p) = params {
            body["params"] = p;
        }
        self.post(&body, None, true).await.map(|_| ())
    }

    /// zaru ITEM-1071: whether a request may be sent again after a rate
    /// limit. Protocol requests and notifications may; a tool call only when
    /// the server lists the tool `readOnlyHint` or `idempotentHint`, or the
    /// call carries an `idempotency_key`, which makes a repeat answer the
    /// first call's result. A write without one is never repeated.
    fn repeatable(&self, method: &str, params: &Value) -> bool {
        if method != "tools/call" {
            return true;
        }
        if has_idempotency_key(&params["arguments"]) {
            return true;
        }
        let Some(name) = params["name"].as_str() else {
            return false;
        };
        self.listed().is_some_and(|l| {
            l.tools.iter().any(|t| {
                t.name == name
                    && t.annotations.as_ref().is_some_and(|a| {
                        a["readOnlyHint"].as_bool() == Some(true)
                            || a["idempotentHint"].as_bool() == Some(true)
                    })
            })
        })
    }

    fn headers(&self) -> Result<HeaderMap, McpError> {
        let mut h = HeaderMap::new();
        h.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
        h.insert(
            ACCEPT,
            HeaderValue::from_static("application/json, text/event-stream"),
        );
        if let Some(t) = self.token() {
            let mut v = HeaderValue::from_str(&format!("Bearer {}", t.expose())).map_err(|_| {
                McpError::Transport("the token holds characters an HTTP header cannot carry".into())
            })?;
            v.set_sensitive(true);
            h.insert(AUTHORIZATION, v);
        }
        if let Some(s) = self.session_id() {
            let v = HeaderValue::from_str(&s)
                .map_err(|_| McpError::Protocol("the session id is not a header value".into()))?;
            h.insert(HeaderName::from_static(SESSION_HEADER), v);
        }
        if let Some(p) = self.protocol_version.lock().expect("protocol lock").clone() {
            if let Ok(v) = HeaderValue::from_str(&p) {
                h.insert(HeaderName::from_static(PROTOCOL_HEADER), v);
            }
        }
        Ok(h)
    }

    async fn post(
        &self,
        body: &Value,
        expect: Option<u64>,
        repeatable: bool,
    ) -> Result<Option<Value>, McpError> {
        // zaru ITEM-1071: a 429 is the server's rate limit. A request that
        // may be repeated (`repeatable`) is sent again after the wait the
        // server asks, within the bound; any other stops at once.
        let budget = rate_limit_budget();
        let mut waited = Duration::ZERO;
        let mut attempt = 0u32;
        let mut resp = loop {
            let headers = self.headers()?;
            if self.opts.debug {
                eprint!(
                    "> POST {}\n{}> {}\n",
                    self.opts.endpoint,
                    describe_headers(&headers, "> "),
                    body
                );
            }
            let resp = self
                .http
                .post(&self.opts.endpoint)
                .headers(headers)
                .body(body.to_string())
                .send()
                .await
                .map_err(|e| {
                    // Without a connection nothing was sent; past that, the
                    // server may have the request.
                    if e.is_connect() || e.is_builder() {
                        McpError::Transport(e.to_string())
                    } else {
                        McpError::NoAnswer(e.to_string())
                    }
                })?;
            if resp.status() != StatusCode::TOO_MANY_REQUESTS {
                break resp;
            }
            let header = resp
                .headers()
                .get(RETRY_AFTER)
                .and_then(|v| v.to_str().ok())
                .map(str::to_owned);
            let text = resp.text().await.unwrap_or_default();
            let delay = rate_limit_delay(retry_after_of(header.as_deref(), &text), attempt);
            if !repeatable {
                let mut said = truncate(text.trim(), 2000);
                said.push_str(
                    " (not sent again: a write without an idempotency_key may not be repeated; give it one and carbon waits out the limit)",
                );
                return Err(McpError::Http {
                    status: 429,
                    body: said,
                });
            }
            if budget.is_zero() || waited + delay > budget {
                let mut said = truncate(text.trim(), 2000);
                if !waited.is_zero() {
                    said.push_str(&format!(
                        " (gave up after waiting {} s in all for the rate limit; {RATE_LIMIT_WAIT_ENV} sets the bound)",
                        waited.as_secs()
                    ));
                }
                return Err(McpError::Http {
                    status: 429,
                    body: said,
                });
            }
            eprintln!(
                "carbon: the server is rate limiting this token (HTTP 429); trying again in {} s",
                delay.as_secs()
            );
            tokio::time::sleep(delay + jitter()).await;
            waited += delay;
            attempt += 1;
        };
        let status = resp.status();
        if let Some(sid) = resp
            .headers()
            .get(SESSION_HEADER)
            .and_then(|v| v.to_str().ok())
        {
            *self.session_id.lock().expect("session lock") = Some(sid.to_string());
        }
        if self.opts.debug {
            eprint!("< {}\n{}", status, describe_headers(resp.headers(), "< "));
        }
        if !status.is_success() {
            let text = resp.text().await.unwrap_or_default();
            return Err(McpError::Http {
                status: status.as_u16(),
                body: truncate(text.trim(), 2000),
            });
        }
        let Some(id) = expect else {
            return Ok(None);
        };
        let ctype = resp
            .headers()
            .get(CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_ascii_lowercase();
        if ctype.starts_with("text/event-stream") {
            let mut parser = SseParser::default();
            loop {
                let chunk = resp
                    .chunk()
                    .await
                    .map_err(|e| McpError::NoAnswer(e.to_string()))?;
                let done = chunk.is_none();
                let events = match chunk {
                    Some(c) => parser.feed(&c),
                    None => parser.finish(),
                };
                for ev in events {
                    if self.opts.debug {
                        eprintln!("< data: {}", ev.data);
                    }
                    if let Some(msg) = match_response(&ev.data, id)? {
                        return Ok(Some(msg));
                    }
                }
                if done {
                    break;
                }
            }
            Err(McpError::Protocol(format!(
                "the event stream ended without a response to request {id}"
            )))
        } else {
            let text = resp
                .text()
                .await
                .map_err(|e| McpError::NoAnswer(e.to_string()))?;
            if self.opts.debug {
                eprintln!("< {text}");
            }
            match match_response(&text, id)? {
                Some(m) => Ok(Some(m)),
                None => Err(McpError::Protocol(format!(
                    "the answer holds no response to request {id}"
                ))),
            }
        }
    }
}

/// The Carbon MCP API version an `initialize` result says the server
/// implements: its `_meta["carbon-scm.com/api"]`, the key each SCM tool
/// carries (carbon-scm ADR-0009 D2, Update of 2026-12-20). `serverInfo` is
/// the server's own name and version, never read as the API's.
pub fn server_api_version(init: &Value) -> Option<&str> {
    init.get("_meta")
        .and_then(|m| m.get(crate::catalog::API_META_KEY))
        .and_then(Value::as_str)
}

/// Find the response to request `id` in one JSON-RPC message or batch.
/// Server requests and notifications in the same stream are skipped.
pub fn match_response(data: &str, id: u64) -> Result<Option<Value>, McpError> {
    if data.trim().is_empty() {
        return Ok(None);
    }
    let v: Value = serde_json::from_str(data)
        .map_err(|e| McpError::Protocol(format!("a message is not JSON ({e})")))?;
    let items = match v {
        Value::Array(a) => a,
        other => vec![other],
    };
    for item in items {
        let is_response = item.get("result").is_some() || item.get("error").is_some();
        let same_id = item.get("id").is_some_and(|i| {
            i.as_u64() == Some(id) || i.as_str().is_some_and(|s| s == id.to_string())
        });
        if is_response && same_id {
            return Ok(Some(item));
        }
    }
    Ok(None)
}

/// The `result` of a JSON-RPC response, or its error.
pub fn rpc_result(msg: Value) -> Result<Value, McpError> {
    if let Some(err) = msg.get("error") {
        return Err(McpError::Rpc {
            code: err.get("code").and_then(Value::as_i64).unwrap_or(0),
            message: err
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
            data: err.get("data").cloned(),
        });
    }
    Ok(msg.get("result").cloned().unwrap_or(Value::Null))
}

/// A `tools/call` result as JSON: `structuredContent` when given, else the
/// text content parsed as JSON, else the text itself. `isError` becomes an error.
/// The text items of a tool result, in order.
fn tool_result_texts(result: &Value) -> Vec<&str> {
    result
        .get("content")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter(|i| i.get("type").and_then(Value::as_str) == Some("text"))
                .filter_map(|i| i.get("text").and_then(Value::as_str))
                .collect()
        })
        .unwrap_or_default()
}

/// Every text item after the first: riders the server adds to the tool's
/// answer, such as a seat's working set (carbon-scm ITEM-17).
pub fn tool_result_riders(result: &Value) -> Vec<&str> {
    tool_result_texts(result).into_iter().skip(1).collect()
}

/// The tool's answer: `structuredContent` when present, else the first text
/// item, parsed as JSON when it is JSON. A later text item is a rider and
/// never part of the answer (carbon-scm ITEM-17).
pub fn parse_tool_result(tool: &str, result: Value) -> Result<Value, McpError> {
    let is_error = result
        .get("isError")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let text = tool_result_texts(&result)
        .first()
        .map(|t| t.to_string())
        .unwrap_or_default();
    let payload = match result.get("structuredContent") {
        Some(v) if !v.is_null() => v.clone(),
        _ => serde_json::from_str::<Value>(&text).unwrap_or_else(|_| Value::String(text.clone())),
    };
    if is_error {
        let message = error_message(&payload).unwrap_or_else(|| {
            if text.is_empty() {
                "the tool reported an error".to_string()
            } else {
                text.clone()
            }
        });
        return Err(McpError::Tool {
            tool: tool.to_string(),
            message,
            result: payload,
        });
    }
    if payload.get("notice_instead_of_result") == Some(&Value::Bool(true)) {
        let said = if text.is_empty() {
            payload.to_string()
        } else {
            text
        };
        return Err(McpError::Held {
            tool: tool.to_string(),
            notice: payload,
            said,
        });
    }
    Ok(payload)
}

fn error_message(v: &Value) -> Option<String> {
    match v {
        Value::String(s) if !s.is_empty() => Some(s.clone()),
        Value::Object(m) => m
            .get("message")
            .or_else(|| m.get("error"))
            .and_then(|e| match e {
                Value::String(s) => Some(s.clone()),
                Value::Object(o) => o.get("message").and_then(Value::as_str).map(str::to_owned),
                _ => None,
            }),
        _ => None,
    }
}

/// True for a header whose value is a credential and must never be shown.
pub fn is_secret_header(name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    n == "authorization"
        || n == "proxy-authorization"
        || n == "cookie"
        || n == "set-cookie"
        || n.contains("token")
        || n.contains("secret")
        || n.contains("api-key")
}

/// Headers as `name: value` lines, credentials redacted.
pub fn describe_headers(h: &HeaderMap, prefix: &str) -> String {
    let mut out = String::new();
    for (name, value) in h {
        let shown = if is_secret_header(name.as_str()) {
            match value.to_str() {
                Ok(s) if s.len() >= 7 && s[..7].eq_ignore_ascii_case("bearer ") => {
                    "Bearer <redacted>".to_string()
                }
                _ => "<redacted>".to_string(),
            }
        } else {
            value.to_str().unwrap_or("<binary>").to_string()
        };
        let _ = writeln!(out, "{prefix}{name}: {shown}");
    }
    out
}

pub(crate) fn truncate(s: &str, max: usize) -> String {
    if s.len() <= max {
        return s.to_string();
    }
    let mut end = max;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}…", &s[..end])
}

/// One server-sent event.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SseEvent {
    pub event: Option<String>,
    pub data: String,
}

/// An incremental `text/event-stream` parser.
#[derive(Debug, Default)]
pub struct SseParser {
    buf: Vec<u8>,
    data: Vec<String>,
    event: Option<String>,
}

impl SseParser {
    /// Feed bytes; answers every event they complete.
    pub fn feed(&mut self, bytes: &[u8]) -> Vec<SseEvent> {
        self.buf.extend_from_slice(bytes);
        let mut out = Vec::new();
        while let Some(pos) = self.buf.iter().position(|&b| b == b'\n') {
            let mut line: Vec<u8> = self.buf.drain(..=pos).collect();
            line.pop();
            if line.last() == Some(&b'\r') {
                line.pop();
            }
            let line = String::from_utf8_lossy(&line).into_owned();
            self.line(&line, &mut out);
        }
        out
    }

    /// End of stream: answers the event still pending, if any.
    pub fn finish(&mut self) -> Vec<SseEvent> {
        let mut out = Vec::new();
        if !self.buf.is_empty() {
            let rest = std::mem::take(&mut self.buf);
            let line = String::from_utf8_lossy(&rest)
                .trim_end_matches('\r')
                .to_string();
            self.line(&line, &mut out);
        }
        self.dispatch(&mut out);
        out
    }

    fn line(&mut self, line: &str, out: &mut Vec<SseEvent>) {
        if line.is_empty() {
            self.dispatch(out);
            return;
        }
        if line.starts_with(':') {
            return;
        }
        let (field, value) = match line.find(':') {
            Some(i) => {
                let v = &line[i + 1..];
                (&line[..i], v.strip_prefix(' ').unwrap_or(v))
            }
            None => (line, ""),
        };
        match field {
            "data" => self.data.push(value.to_string()),
            "event" => self.event = Some(value.to_string()),
            _ => {}
        }
    }

    fn dispatch(&mut self, out: &mut Vec<SseEvent>) {
        if self.data.is_empty() {
            self.event = None;
            return;
        }
        out.push(SseEvent {
            event: self.event.take(),
            data: self.data.join("\n"),
        });
        self.data.clear();
    }
}

#[cfg(test)]
mod tests {
    /// zaru ITEM-1875: a redirect to another origin is not followed, so a
    /// tool call's JSON-RPC body (patches, page bodies) never goes to a host
    /// the person did not name. The answer is a failure, and the other origin
    /// (here another port) receives nothing.
    #[tokio::test]
    async fn a_redirect_to_another_origin_is_not_followed() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicUsize, Ordering};

        let hits = Arc::new(AtomicUsize::new(0));
        let counted = hits.clone();
        let elsewhere = axum::Router::new().route(
            "/api/mcp",
            axum::routing::post(move || {
                let counted = counted.clone();
                async move {
                    counted.fetch_add(1, Ordering::SeqCst);
                    "{}"
                }
            }),
        );
        let other = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let target = format!("http://{}/api/mcp", other.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(other, elsewhere).await.unwrap() });

        let origin = axum::Router::new().route(
            "/api/mcp",
            axum::routing::post(move || {
                let target = target.clone();
                async move {
                    (
                        axum::http::StatusCode::TEMPORARY_REDIRECT,
                        [(axum::http::header::LOCATION, target)],
                    )
                }
            }),
        );
        let named = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!("http://{}/api/mcp", named.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(named, origin).await.unwrap() });

        let client = super::McpClient::new(super::ClientOptions {
            endpoint,
            token: None,
            debug: false,
            ignore_version: true,
        })
        .unwrap();
        assert!(
            client
                .request("tools/list", serde_json::json!({}))
                .await
                .is_err(),
            "a cross-origin redirect was answered as a success"
        );
        assert_eq!(
            hits.load(Ordering::SeqCst),
            0,
            "the other origin was sent the body"
        );
    }

    /// zaru ITEM-1071: a 429 waits what the server asks, at least a second,
    /// doubling on each retry up to 30 seconds.
    #[test]
    fn a_rate_limit_waits_what_the_server_asks_and_doubles() {
        use std::time::Duration;
        let d = |after: Option<u64>, attempt: u32| super::rate_limit_delay(after, attempt);
        assert_eq!(d(Some(1), 0), Duration::from_secs(1));
        assert_eq!(d(Some(1), 1), Duration::from_secs(2));
        assert_eq!(d(Some(1), 3), Duration::from_secs(8));
        assert_eq!(d(Some(5), 0), Duration::from_secs(5));
        assert_eq!(d(None, 0), Duration::from_secs(1));
        assert_eq!(d(Some(0), 0), Duration::from_secs(1));
        assert_eq!(d(Some(1), 10), Duration::from_secs(30));
        assert_eq!(
            super::retry_after_of(
                None,
                r#"{"jsonrpc":"2.0","id":null,"error":{"code":-32005,"message":"Per-token MCP rate limit exceeded.","data":{"retryAfterSec":3}}}"#
            ),
            Some(3)
        );
        assert_eq!(super::retry_after_of(Some("7"), "not json"), Some(7));
        assert_eq!(super::retry_after_of(None, "not json"), None);
    }

    use super::*;

    #[test]
    fn sse_joins_data_lines_and_skips_comments() {
        let mut p = SseParser::default();
        let mut events = p.feed(b": keep-alive\n\nevent: message\ndata: {\"a\":\ndata: 1}\n\n");
        events.extend(p.feed(b"data: {\"b\":2}\r\n"));
        events.extend(p.finish());
        assert_eq!(
            events,
            vec![
                SseEvent {
                    event: Some("message".into()),
                    data: "{\"a\":\n1}".into()
                },
                SseEvent {
                    event: None,
                    data: "{\"b\":2}".into()
                },
            ]
        );
    }

    #[test]
    fn sse_handles_split_chunks() {
        let mut p = SseParser::default();
        assert!(p.feed(b"da").is_empty());
        assert!(p.feed(b"ta: x\n").is_empty());
        assert_eq!(p.feed(b"\n").len(), 1);
    }

    #[test]
    fn match_response_skips_other_messages() {
        let note = r#"{"jsonrpc":"2.0","method":"notifications/message","params":{}}"#;
        assert!(match_response(note, 3).unwrap().is_none());
        let other = r#"{"jsonrpc":"2.0","id":2,"result":{}}"#;
        assert!(match_response(other, 3).unwrap().is_none());
        let batch =
            r#"[{"jsonrpc":"2.0","method":"x"},{"jsonrpc":"2.0","id":3,"result":{"ok":true}}]"#;
        assert_eq!(
            match_response(batch, 3).unwrap().unwrap()["result"]["ok"],
            true
        );
    }

    #[test]
    fn tool_result_prefers_structured_then_text_json() {
        let r = json!({"content":[{"type":"text","text":"{\"x\":1}"}]});
        assert_eq!(parse_tool_result("t", r).unwrap(), json!({"x": 1}));
        let r = json!({"content":[{"type":"text","text":"plain"}],"structuredContent":{"y":2}});
        assert_eq!(parse_tool_result("t", r).unwrap(), json!({"y": 2}));
        let r = json!({"content":[{"type":"text","text":"not json"}]});
        assert_eq!(parse_tool_result("t", r).unwrap(), json!("not json"));
    }

    /// carbon-scm ITEM-17: a seat-grant reply carries the seat's working set
    /// (Carbon Forge ADR-0238 D4) as a second text item; the payload is the
    /// first, and the rider never hides it.
    #[test]
    fn a_second_text_item_does_not_hide_the_payload() {
        let r = json!({"content":[
            {"type":"text","text":"{\"manifest_sha256\":\"ab\"}"},
            {"type":"text","text":"{\"_working_on\":{\"items\":[\"zaru/ITEM-1\"],\"more\":0,\"expand\":\"seats.working_set\"}}"}
        ]});
        assert_eq!(
            parse_tool_result("trees.materialize", r).unwrap(),
            json!({"manifest_sha256": "ab"})
        );
        let e = parse_tool_result(
            "trees.get",
            json!({"isError": true, "content":[
                {"type":"text","text":"No tree at repos/x."},
                {"type":"text","text":"{\"_working_on\":{\"items\":[],\"more\":0}}"}
            ]}),
        )
        .unwrap_err();
        assert_eq!(e.to_string(), "trees.get: No tree at repos/x.");
    }

    #[test]
    fn the_riders_are_the_text_items_after_the_first() {
        let r = json!({"content":[
            {"type":"text","text":"{}"},
            {"type":"image","data":"x"},
            {"type":"text","text":"{\"_working_on\":{\"items\":[],\"more\":0}}"}
        ]});
        assert_eq!(
            tool_result_riders(&r),
            vec!["{\"_working_on\":{\"items\":[],\"more\":0}}"]
        );
        assert!(tool_result_riders(&json!({"content":[{"type":"text","text":"{}"}]})).is_empty());
    }

    #[test]
    fn tool_error_carries_the_message() {
        let r = json!({"isError": true, "content":[{"type":"text","text":"No tree at repos/x."}]});
        let e = parse_tool_result("trees.get", r).unwrap_err();
        assert_eq!(e.to_string(), "trees.get: No tree at repos/x.");
    }

    #[test]
    fn authorization_is_redacted() {
        let mut h = HeaderMap::new();
        h.insert(
            AUTHORIZATION,
            HeaderValue::from_static("Bearer s3cr3t-value"),
        );
        h.insert("x-api-token", HeaderValue::from_static("abc"));
        h.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
        let shown = describe_headers(&h, "> ");
        assert!(shown.contains("authorization: Bearer <redacted>"));
        assert!(shown.contains("x-api-token: <redacted>"));
        assert!(shown.contains("content-type: application/json"));
        assert!(!shown.contains("s3cr3t"));
        assert!(!shown.contains("abc"));
    }

    #[test]
    fn semver_parsing() {
        assert_eq!(parse_semver("1.0.0"), Some((1, 0, 0)));
        assert_eq!(parse_semver("v2.3.4-rc.1+b5"), Some((2, 3, 4)));
        assert_eq!(parse_semver("3f2a9c1"), None);
        assert_eq!(parse_semver("1.0"), None);
        assert_eq!(parse_semver("1.0.0.0"), None);
    }

    #[test]
    fn compat_branches() {
        assert_eq!(
            compat("1.2.3", &[1], Some("1.2.3")),
            Compat::Equal {
                server: "1.2.3".into()
            }
        );
        assert_eq!(
            compat("1.2.3", &[1], Some("1.3.0")),
            Compat::ServerNewer {
                server: "1.3.0".into()
            }
        );
        assert_eq!(
            compat("1.2.3", &[1], Some("1.2.4")),
            Compat::ServerNewer {
                server: "1.2.4".into()
            }
        );
        assert_eq!(
            compat("1.2.3", &[1], Some("1.1.9")),
            Compat::ServerOlder {
                server: "1.1.9".into()
            }
        );
        assert_eq!(
            compat("1.2.3", &[1], Some("2.0.0")),
            Compat::MajorMismatch {
                server: "2.0.0".into()
            }
        );
        assert_eq!(
            compat("1.2.3", &[1], Some("9b1c2d3")),
            Compat::NotAdvertised {
                server: Some("9b1c2d3".into())
            }
        );
        assert_eq!(
            compat("1.2.3", &[1], None),
            Compat::NotAdvertised { server: None }
        );
    }

    #[test]
    fn a_client_that_accepts_two_majors_refuses_every_other() {
        let of = |server: &str| compat("4.2.0", &[4, 5], Some(server));
        let server = |v: &str| v.to_string();
        assert_eq!(
            of("5.0.0"),
            Compat::ServerNewer {
                server: server("5.0.0")
            }
        );
        assert_eq!(
            of("4.1.0"),
            Compat::ServerOlder {
                server: server("4.1.0")
            }
        );
        for other in ["3.6.0", "6.0.0"] {
            assert_eq!(
                of(other),
                Compat::MajorMismatch {
                    server: server(other)
                }
            );
        }
        // The client that carries the newer catalog accepts the older server.
        assert_eq!(
            compat("5.0.0", &[4, 5], Some("4.2.0")),
            Compat::ServerOlder {
                server: server("4.2.0")
            }
        );
    }

    /// The site reads the file at each release cut for `/cli/releases.json`.
    #[test]
    fn the_release_names_the_majors_this_carbon_accepts() {
        let v: serde_json::Value =
            serde_json::from_str(include_str!("../release/api-majors.json")).unwrap();
        assert_eq!(
            v,
            serde_json::json!({
                "format": "carbon-release-api-majors/1",
                "api_majors": MCP_API_MAJORS,
            })
        );
        let own = parse_semver(MCP_API_VERSION).unwrap().0;
        assert!(MCP_API_MAJORS.contains(&own), "{own}");
    }

    #[test]
    fn bare_hosts_become_mcp_endpoints() {
        assert_eq!(
            normalize_server("acme.carbonforge.dev"),
            "https://acme.carbonforge.dev/api/mcp"
        );
        assert_eq!(
            normalize_server("https://acme.carbonforge.dev/"),
            "https://acme.carbonforge.dev/api/mcp"
        );
        assert_eq!(
            normalize_server("http://127.0.0.1:8080/mcp/"),
            "http://127.0.0.1:8080/mcp"
        );
        assert_eq!(
            normalize_server(" https://carbonforge.dev/api/mcp "),
            "https://carbonforge.dev/api/mcp"
        );
    }

    #[test]
    fn compat_warnings_name_carbon_upgrade() {
        let w = compat_warning(
            &Compat::ServerNewer {
                server: "1.1.0".into(),
            },
            "1.0.0",
        )
        .unwrap();
        assert!(w.contains("Carbon MCP API 1.1.0"));
        assert!(w.contains("`carbon upgrade`"), "{w}");
        assert!(w.contains("Carbon MCP API 1.x"), "{w}");
        assert!(
            compat_warning(
                &Compat::Equal {
                    server: "1.0.0".into()
                },
                "1.0.0"
            )
            .is_none()
        );
    }
}
