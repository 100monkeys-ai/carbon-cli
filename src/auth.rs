//! Credentials (ADR-0002 D4, carbon-scm ADR-0008): a token comes from
//! `--token-stdin`, from `CARBON_TOKEN`, or from the OS keychain after
//! `carbon auth login`, which keeps either a pasted token or an OAuth grant
//! (refreshed here before it runs out). Neither is ever accepted as an
//! argument, printed, or written to a plain file by the CLI.

use std::fmt;
use std::io::{BufRead, IsTerminal};
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use serde::Serialize;

/// The keychain service every token is stored under; the account is the
/// server URL, with `#profile=<name>` after it for a named profile.
pub const KEYRING_SERVICE: &str = "carbon-cli";
/// Environment variable naming the credential profile (`--profile`).
pub const PROFILE_ENV: &str = "CARBON_PROFILE";
/// The profile every login without `--profile` uses.
pub const DEFAULT_PROFILE: &str = "default";
/// Environment variable holding a token.
pub const TOKEN_ENV: &str = "CARBON_TOKEN";
/// Set to `off` to never consult the OS keychain (useful in CI).
pub const KEYRING_ENV: &str = "CARBON_KEYRING";
/// Seconds one OS keychain call may take before carbon stops (zaru ITEM-943).
pub const KEYCHAIN_TIMEOUT_ENV: &str = "CARBON_KEYCHAIN_TIMEOUT";
/// The bound on one OS keychain call unless `CARBON_KEYCHAIN_TIMEOUT` sets one.
pub const KEYCHAIN_TIMEOUT_DEFAULT_SECS: u64 = 10;

/// A bearer token. Its `Debug` and `Display` never show the value.
#[derive(Clone, PartialEq, Eq)]
pub struct Token(String);

impl Token {
    pub fn new(raw: &str) -> Result<Self> {
        let t = raw.trim();
        if t.is_empty() {
            bail!("the token is empty");
        }
        if t.chars().any(|c| c.is_control() || c.is_whitespace()) {
            bail!("the token holds whitespace or control characters");
        }
        Ok(Self(t.to_string()))
    }

    /// The raw value, for the Authorization header only.
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for Token {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Token(<redacted>)")
    }
}

impl fmt::Display for Token {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("<redacted>")
    }
}

/// Where the token in use came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum TokenSource {
    Stdin,
    Env,
    Keychain,
    /// An OAuth grant in the keychain (ADR-0008).
    KeychainOauth,
    None,
}

impl fmt::Display for TokenSource {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            TokenSource::Stdin => "stdin (--token-stdin)",
            TokenSource::Env => "the CARBON_TOKEN environment variable",
            TokenSource::Keychain => "the OS keychain",
            TokenSource::KeychainOauth => "the OS keychain (OAuth sign-in)",
            TokenSource::None => "none",
        })
    }
}

/// The token resolved for one invocation.
#[derive(Debug, Clone)]
pub struct Resolved {
    pub token: Option<Token>,
    pub source: TokenSource,
    /// Why the keychain could not be read, when it could not.
    pub keychain_error: Option<String>,
    /// When an OAuth sign-in's access token expires (Unix seconds).
    pub oauth_expires_at: Option<i64>,
}

impl Resolved {
    /// The token a request to `server` carries: none for an anonymous call,
    /// and a refusal, before any request, when the keychain held a
    /// credential it could not read (carbon-scm spec R13.8). A request sent
    /// on without it would be refused by the server as unauthenticated,
    /// hiding the reason.
    pub fn for_request(self, server: &str) -> Result<Option<Token>> {
        match (self.token, self.keychain_error) {
            (None, Some(e)) => bail!(
                "could not read the token for {server} from the OS keychain ({e}); nothing was sent. Retry, set CARBON_TOKEN, or set CARBON_KEYRING=off to call with no token."
            ),
            (token, _) => Ok(token),
        }
    }
}

/// What the keychain holds for a server.
#[derive(Debug, Clone)]
pub enum Stored {
    Token(Token),
    Oauth(crate::oauth::Grant),
}

/// Read a token from the first line of a reader.
pub fn read_token(reader: &mut impl BufRead) -> Result<Token> {
    let mut line = String::new();
    reader
        .read_line(&mut line)
        .context("could not read a token from stdin")?;
    Token::new(&line).context("no token was read from stdin")
}

/// The token in `CARBON_TOKEN`, if set.
pub fn from_env() -> Result<Option<Token>> {
    match std::env::var(TOKEN_ENV) {
        Ok(v) if !v.trim().is_empty() => Token::new(&v)
            .map(Some)
            .with_context(|| format!("{TOKEN_ENV} does not hold a usable token")),
        _ => Ok(None),
    }
}

/// False when `CARBON_KEYRING` turns the keychain off.
pub fn keychain_enabled() -> bool {
    let v = std::env::var(KEYRING_ENV)
        .unwrap_or_default()
        .to_ascii_lowercase();
    !matches!(v.as_str(), "off" | "0" | "false" | "no" | "none")
}

/// A profile name: 1 to 32 lowercase letters, digits and dashes.
pub fn check_profile(name: &str) -> Result<()> {
    let ok = !name.is_empty()
        && name.len() <= 32
        && name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-');
    if !ok {
        bail!(
            "the profile {name:?} is refused. A profile name is 1 to 32 lowercase letters, digits and dashes."
        );
    }
    Ok(())
}

/// A named profile, or `None` for the default one.
fn named(profile: Option<&str>) -> Option<&str> {
    profile.filter(|p| !p.is_empty() && *p != DEFAULT_PROFILE)
}

/// The keychain account for a server and profile: the server's URL without
/// a trailing slash, the account every login has always used, and for a
/// named profile `#profile=<name>` after it, so two profiles on one server
/// keep separate credentials.
pub fn account(server: &str, profile: Option<&str>) -> String {
    let base = server.trim().trim_end_matches('/');
    match named(profile) {
        Some(p) => format!("{base}#profile={p}"),
        None => base.to_string(),
    }
}

/// Where credentials are kept, by keychain account: the OS keychain, or a
/// map in the tests.
trait CredStore {
    fn get(&self, account: &str) -> Result<Option<String>>;
    fn set(&self, account: &str, secret: &str) -> Result<()>;
    fn delete(&self, account: &str) -> Result<bool>;
}

struct OsKeychain;

fn entry(account: &str) -> Result<keyring::Entry> {
    keyring::Entry::new(KEYRING_SERVICE, account)
        .map_err(|e| anyhow!("the OS keychain is not available: {e}"))
}

impl CredStore for OsKeychain {
    fn get(&self, account: &str) -> Result<Option<String>> {
        match entry(account)?.get_password() {
            Ok(p) => Ok(Some(p)),
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(e) => Err(anyhow!("the OS keychain could not be read: {e}")),
        }
    }
    fn set(&self, account: &str, secret: &str) -> Result<()> {
        entry(account)?
            .set_password(secret)
            .map_err(|e| anyhow!("the OS keychain refused the credential: {e}"))
    }
    fn delete(&self, account: &str) -> Result<bool> {
        match entry(account)?.delete_credential() {
            Ok(()) => Ok(true),
            Err(keyring::Error::NoEntry) => Ok(false),
            Err(e) => Err(anyhow!("the OS keychain could not remove the token: {e}")),
        }
    }
}

fn get_in(store: &dyn CredStore, server: &str, profile: Option<&str>) -> Result<Option<String>> {
    store.get(&account(server, profile))
}

fn put_in(
    store: &dyn CredStore,
    server: &str,
    profile: Option<&str>,
    secret: String,
) -> Result<()> {
    store.set(&account(server, profile), &secret)
}

fn delete_in(store: &dyn CredStore, server: &str, profile: Option<&str>) -> Result<bool> {
    store.delete(&account(server, profile))
}

/// How long one OS keychain call may take: `CARBON_KEYCHAIN_TIMEOUT`
/// seconds, 10 by default.
pub fn keychain_timeout() -> Result<Duration> {
    match std::env::var(KEYCHAIN_TIMEOUT_ENV) {
        Ok(v) if !v.trim().is_empty() => match v.trim().parse::<u64>() {
            Ok(s @ 1..=600) => Ok(Duration::from_secs(s)),
            _ => bail!("{KEYCHAIN_TIMEOUT_ENV} is a whole number of seconds from 1 to 600."),
        },
        _ => Ok(Duration::from_secs(KEYCHAIN_TIMEOUT_DEFAULT_SECS)),
    }
}

/// An OS keychain that did not answer within its bound (zaru ITEM-943): a
/// locked keyring waits on an unlock prompt that, with no desktop session to
/// show it, never comes.
#[derive(Debug)]
pub struct KeychainStalled {
    pub after: Duration,
}

impl fmt::Display for KeychainStalled {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "the OS keychain did not answer within {} s: it is locked, or its service is not answering, and is waiting on an unlock prompt no one can see here. Unlock it (on Linux, `gnome-keyring-daemon --replace --unlock` reads the keyring password on stdin; or sign in to a desktop session), then run carbon again. Without a keychain, pass the token in CARBON_TOKEN or with --token-stdin, and set CARBON_KEYRING=off.",
            self.after.as_secs()
        )
    }
}

impl std::error::Error for KeychainStalled {}

/// One OS keychain call, bounded by `timeout`. A stalled call's blocking
/// thread is left behind: the run ends without waiting for it.
async fn bounded_in<T: Send + 'static>(
    timeout: Duration,
    f: impl FnOnce() -> Result<T> + Send + 'static,
) -> Result<T> {
    match tokio::time::timeout(timeout, tokio::task::spawn_blocking(f)).await {
        Ok(joined) => joined?,
        Err(_) => Err(anyhow!(KeychainStalled { after: timeout })),
    }
}

async fn bounded<T: Send + 'static>(f: impl FnOnce() -> Result<T> + Send + 'static) -> Result<T> {
    bounded_in(keychain_timeout()?, f).await
}

/// What the keychain holds for a server: a token or an OAuth grant.
pub async fn keychain_get(server: &str, profile: Option<&str>) -> Result<Option<Stored>> {
    if !keychain_enabled() {
        return Ok(None);
    }
    let (server, profile) = (server.to_string(), profile.map(str::to_owned));
    bounded(move || {
        Ok(match get_in(&OsKeychain, &server, profile.as_deref())? {
            Some(p) => Some(match crate::oauth::Grant::from_json(&p) {
                Some(g) => Stored::Oauth(g),
                None => Stored::Token(Token::new(&p)?),
            }),
            None => None,
        })
    })
    .await
}

async fn keychain_put(server: &str, profile: Option<&str>, secret: String) -> Result<()> {
    if !keychain_enabled() {
        bail!("the OS keychain is turned off ({KEYRING_ENV}); use CARBON_TOKEN instead");
    }
    let (server, profile) = (server.to_string(), profile.map(str::to_owned));
    bounded(move || put_in(&OsKeychain, &server, profile.as_deref(), secret)).await
}

/// Store a token in the keychain for a server and profile.
pub async fn keychain_set(server: &str, profile: Option<&str>, token: &Token) -> Result<()> {
    keychain_put(server, profile, token.expose().to_string()).await
}

/// Store an OAuth grant in the keychain for a server and profile (ADR-0008 D3).
pub async fn keychain_set_grant(
    server: &str,
    profile: Option<&str>,
    grant: &crate::oauth::Grant,
) -> Result<()> {
    keychain_put(server, profile, grant.to_json()).await
}

/// Remove a server and profile's credential from the keychain; answers
/// whether one was there. Other profiles keep theirs.
pub async fn keychain_delete(server: &str, profile: Option<&str>) -> Result<bool> {
    if !keychain_enabled() {
        bail!("the OS keychain is turned off ({KEYRING_ENV})");
    }
    let (server, profile) = (server.to_string(), profile.map(str::to_owned));
    bounded(move || delete_in(&OsKeychain, &server, profile.as_deref())).await
}

/// A token exchanged under a grant-backed profile's seat grant (Carbon Forge
/// ADR-0227 D5), held with its expiry (Unix seconds), the grant it was
/// exchanged under, and the seat and session the exchange answered. It is
/// never a refresh token: when it nears its expiry the profile exchanges
/// again.
#[derive(Debug, Clone)]
pub struct Held {
    pub token: Token,
    pub expires_at: i64,
    /// The seat grant it was exchanged under (zaru ITEM-1041).
    pub grant: String,
    /// The seat the exchange answered (zaru ITEM-1064).
    pub seat: Option<String>,
    /// The session the exchange opened or resumed on that seat.
    pub session: Option<String>,
}

impl Held {
    /// Still good for a call: more than a minute left.
    pub fn fresh(&self, now: i64) -> bool {
        self.expires_at - now > 60
    }
}

/// The keychain account a grant-backed profile keeps its held token under.
pub fn held_account(server: &str, profile: &str) -> String {
    format!("{}#exchanged", account(server, Some(profile)))
}

/// What the keychain keeps for a held token.
pub fn held_secret(held: &Held) -> String {
    serde_json::json!({
        "access_token": held.token.expose(),
        "expires_at": held.expires_at,
        "grant": held.grant,
        "seat": held.seat,
        "session": held.session,
    })
    .to_string()
}

/// A kept held token, taken only under the grant it was exchanged under
/// (zaru ITEM-1041): a profile pointed at another grant, or a token kept
/// before the grant was kept with it, holds none and exchanges again.
pub fn held_from(raw: &str, grant: &str) -> Option<Held> {
    let v: serde_json::Value = serde_json::from_str(raw).ok()?;
    let kept = v.get("grant")?.as_str()?;
    if !kept.eq_ignore_ascii_case(grant) {
        return None;
    }
    let text = |k: &str| v.get(k).and_then(|x| x.as_str()).map(str::to_string);
    Some(Held {
        token: Token::new(v.get("access_token")?.as_str()?).ok()?,
        expires_at: v.get("expires_at")?.as_i64()?,
        grant: kept.to_string(),
        seat: text("seat"),
        session: text("session"),
    })
}

/// The token a grant-backed profile holds under `grant`, if the keychain
/// has one. A keychain that is off, unreadable or holding something else,
/// or another grant's token, holds none: the profile then exchanges.
pub async fn held_get(server: &str, profile: &str, grant: &str) -> Option<Held> {
    if !keychain_enabled() {
        return None;
    }
    let acct = held_account(server, profile);
    let raw = bounded(move || OsKeychain.get(&acct)).await.ok()??;
    held_from(&raw, grant)
}

/// Keep a grant-backed profile's exchanged token; a keychain that is off or
/// refuses it keeps nothing, and the next invocation exchanges again.
pub async fn held_set(server: &str, profile: &str, held: &Held) {
    if !keychain_enabled() {
        return;
    }
    let acct = held_account(server, profile);
    let secret = held_secret(held);
    let _ = bounded(move || OsKeychain.set(&acct, &secret)).await;
}

/// Drop a grant-backed profile's held token; answers whether one was there.
pub async fn held_delete(server: &str, profile: &str) -> bool {
    if !keychain_enabled() {
        return false;
    }
    let acct = held_account(server, profile);
    matches!(bounded(move || OsKeychain.delete(&acct)).await, Ok(true))
}

/// Resolve the token for one invocation: `--token-stdin`, then
/// `CARBON_TOKEN`, then the keychain.
pub async fn resolve(server: &str, profile: Option<&str>, token_stdin: bool) -> Result<Resolved> {
    if token_stdin {
        let token = read_token(&mut std::io::stdin().lock())?;
        return Ok(Resolved {
            token: Some(token),
            source: TokenSource::Stdin,
            keychain_error: None,
            oauth_expires_at: None,
        });
    }
    if let Some(token) = from_env()? {
        return Ok(Resolved {
            token: Some(token),
            source: TokenSource::Env,
            keychain_error: None,
            oauth_expires_at: None,
        });
    }
    let none = |e: Option<String>| Resolved {
        token: None,
        source: TokenSource::None,
        keychain_error: e,
        oauth_expires_at: None,
    };
    Ok(match keychain_get(server, profile).await {
        Ok(Some(Stored::Token(token))) => Resolved {
            token: Some(token),
            source: TokenSource::Keychain,
            keychain_error: None,
            oauth_expires_at: None,
        },
        Ok(Some(Stored::Oauth(grant))) => {
            let grant = if grant.needs_refresh(crate::oauth::now()) {
                let http = crate::oauth::http()?;
                let fresh = crate::oauth::refresh(&http, &grant).await.map_err(|e| {
                    anyhow!(
                        "Your sign-in to {server} has expired; run `carbon auth login`. ({e:#})"
                    )
                })?;
                keychain_set_grant(server, profile, &fresh).await?;
                fresh
            } else {
                grant
            };
            Resolved {
                token: Some(Token::new(&grant.access_token)?),
                source: TokenSource::KeychainOauth,
                keychain_error: None,
                oauth_expires_at: Some(grant.expires_at),
            }
        }
        Ok(None) => none(None),
        // A stalled keychain stops the run with its sentence: going on with
        // no token would only answer the server's 401 in its place.
        Err(e) if e.downcast_ref::<KeychainStalled>().is_some() => return Err(e),
        Err(e) => none(Some(e.to_string())),
    })
}

/// Ask for a token for `auth login`: hidden input on a terminal, else the
/// first line of stdin.
pub fn prompt_token(server: &str) -> Result<Token> {
    if std::io::stdin().is_terminal() {
        let raw = rpassword::prompt_password(format!(
            "Paste a Carbon API token for {server} (input hidden): "
        ))
        .context("could not read the token from the terminal")?;
        Token::new(&raw)
    } else {
        read_token(&mut std::io::stdin().lock())
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_held_token_has_its_own_account_and_a_minute_of_margin() {
        assert_eq!(
            super::held_account("https://h.example/api/mcp/", "worker-5"),
            "https://h.example/api/mcp#profile=worker-5#exchanged"
        );
        let held = super::Held {
            token: super::Token::new("t").unwrap(),
            expires_at: 1000,
            grant: "g".to_string(),
            seat: None,
            session: None,
        };
        assert!(held.fresh(939));
        assert!(!held.fresh(940));
    }

    /// zaru ITEM-1041: a held token is taken only under the grant it was
    /// exchanged under, so a profile pointed at a new grant exchanges again
    /// instead of acting with the old grant's token. ITEM-1064: it keeps the
    /// seat and session the exchange answered.
    #[test]
    fn a_held_token_is_taken_only_under_the_grant_it_was_exchanged_under() {
        const OLD: &str = "6f1c2a3b-0000-4000-8000-0000000000a1";
        const NEW: &str = "6f1c2a3b-0000-4000-8000-0000000000a2";
        let held = super::Held {
            token: super::Token::new("t").unwrap(),
            expires_at: 1000,
            grant: OLD.to_string(),
            seat: Some("worker-5".to_string()),
            session: Some("6f1c2a3b-0000-4000-8000-0000000000d4".to_string()),
        };
        let raw = super::held_secret(&held);
        let back = super::held_from(&raw, OLD).expect("taken under its own grant");
        assert_eq!(back.token.expose(), "t");
        assert_eq!(back.expires_at, 1000);
        assert_eq!(back.seat.as_deref(), Some("worker-5"));
        assert_eq!(
            back.session.as_deref(),
            Some("6f1c2a3b-0000-4000-8000-0000000000d4")
        );
        assert!(
            super::held_from(&raw, NEW).is_none(),
            "another grant's token"
        );
        // A token held before the grant was kept with it names no grant: never taken.
        let before = r#"{"access_token":"t","expires_at":1000}"#;
        assert!(super::held_from(before, OLD).is_none());
    }

    use super::*;

    fn resolved(token: Option<&str>, keychain_error: Option<&str>) -> Resolved {
        Resolved {
            token: token.map(|t| Token::new(t).unwrap()),
            source: if token.is_some() {
                TokenSource::Keychain
            } else {
                TokenSource::None
            },
            keychain_error: keychain_error.map(str::to_owned),
            oauth_expires_at: None,
        }
    }

    // carbon-scm spec R13.8: a profile's credential is its store entry. When
    // the store cannot be read the client has no credential to act with, and
    // must stop before any request rather than send it with no bearer.
    #[test]
    fn a_keychain_that_cannot_be_read_stops_the_call_before_any_request() {
        let e = resolved(None, Some("the OS keychain could not be read: timed out"))
            .for_request(SERVER)
            .unwrap_err()
            .to_string();
        assert_eq!(
            e,
            format!(
                "could not read the token for {SERVER} from the OS keychain (the OS keychain could not be read: timed out); nothing was sent. Retry, set CARBON_TOKEN, or set CARBON_KEYRING=off to call with no token."
            )
        );
    }

    #[test]
    fn no_stored_credential_is_an_anonymous_call_and_a_stored_one_is_sent() {
        assert!(resolved(None, None).for_request(SERVER).unwrap().is_none());
        assert_eq!(
            resolved(Some("tok"), None)
                .for_request(SERVER)
                .unwrap()
                .unwrap()
                .expose(),
            "tok"
        );
    }

    #[test]
    fn token_never_formats_its_value() {
        let t = Token::new("  abc.def-123\n").unwrap();
        assert_eq!(t.expose(), "abc.def-123");
        assert_eq!(format!("{t:?}"), "Token(<redacted>)");
        assert_eq!(format!("{t}"), "<redacted>");
    }

    #[test]
    fn token_rejects_empty_and_inner_whitespace() {
        assert!(Token::new("   ").is_err());
        assert!(Token::new("ab cd").is_err());
    }

    #[test]
    fn read_token_takes_the_first_line() {
        let mut r = std::io::Cursor::new(b"tok123\nignored\n".to_vec());
        assert_eq!(read_token(&mut r).unwrap().expose(), "tok123");
    }

    #[derive(Default)]
    struct MemStore(std::sync::Mutex<std::collections::HashMap<String, String>>);

    impl CredStore for MemStore {
        fn get(&self, account: &str) -> Result<Option<String>> {
            Ok(self.0.lock().unwrap().get(account).cloned())
        }
        fn set(&self, account: &str, secret: &str) -> Result<()> {
            self.0
                .lock()
                .unwrap()
                .insert(account.to_string(), secret.to_string());
            Ok(())
        }
        fn delete(&self, account: &str) -> Result<bool> {
            Ok(self.0.lock().unwrap().remove(account).is_some())
        }
    }

    #[test]
    fn account_drops_trailing_slash() {
        assert_eq!(
            account("https://carbonforge.dev/api/mcp/", None),
            "https://carbonforge.dev/api/mcp"
        );
    }

    const SERVER: &str = "https://acme.carbonforge.dev/api/mcp";

    #[test]
    fn the_default_profile_keeps_the_account_of_every_existing_login() {
        assert_eq!(account(SERVER, None), SERVER);
        assert_eq!(account(SERVER, Some("default")), SERVER);
    }

    #[test]
    fn a_named_profile_is_its_own_account_on_the_same_server() {
        assert_eq!(
            account(SERVER, Some("release")),
            format!("{SERVER}#profile=release")
        );
        assert_ne!(account(SERVER, Some("release")), account(SERVER, None));
    }

    #[test]
    fn a_profile_name_is_short_lowercase_letters_digits_and_dashes() {
        for good in ["release", "ci-2", "a"] {
            assert!(check_profile(good).is_ok(), "{good}");
        }
        for bad in ["", "Release", "a b", "x#y", "x/y", &"a".repeat(33)] {
            assert!(check_profile(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn two_profiles_on_one_server_keep_separate_credentials() {
        let store = MemStore::default();
        put_in(&store, SERVER, None, "agent-token".into()).unwrap();
        put_in(&store, SERVER, Some("release"), "release-token".into()).unwrap();
        assert_eq!(
            get_in(&store, SERVER, None).unwrap().as_deref(),
            Some("agent-token")
        );
        assert_eq!(
            get_in(&store, SERVER, Some("release")).unwrap().as_deref(),
            Some("release-token")
        );
    }

    #[test]
    fn logging_out_of_one_profile_leaves_the_other() {
        let store = MemStore::default();
        put_in(&store, SERVER, None, "agent-token".into()).unwrap();
        put_in(&store, SERVER, Some("release"), "release-token".into()).unwrap();
        assert!(delete_in(&store, SERVER, Some("release")).unwrap());
        assert_eq!(get_in(&store, SERVER, Some("release")).unwrap(), None);
        assert_eq!(
            get_in(&store, SERVER, None).unwrap().as_deref(),
            Some("agent-token")
        );
        assert!(!delete_in(&store, SERVER, Some("release")).unwrap());
    }

    /// zaru ITEM-943: every keychain call is bounded, and its stall says the
    /// keychain is locked or not answering, how to unlock it, and the ways
    /// round it the reference client gives (CARBON_TOKEN, --token-stdin).
    #[tokio::test]
    async fn a_keychain_call_that_never_answers_stops_at_its_bound_saying_how_to_unlock() {
        let started = std::time::Instant::now();
        // The test's runtime waits for the stalled thread when it drops, so
        // the stall here is long beside the bound but short beside a hang.
        let e = bounded_in(Duration::from_secs(1), || {
            std::thread::sleep(Duration::from_secs(4));
            Ok(())
        })
        .await
        .unwrap_err();
        assert!(started.elapsed() < Duration::from_secs(3));
        assert!(e.downcast_ref::<KeychainStalled>().is_some());
        let said = e.to_string();
        for part in [
            "the OS keychain did not answer within 1 s",
            "locked",
            "Unlock it",
            "CARBON_TOKEN",
            "--token-stdin",
        ] {
            assert!(said.contains(part), "{part}: {said}");
        }
    }

    #[tokio::test]
    async fn a_keychain_call_that_answers_answers_as_before() {
        let store = MemStore::default();
        put_in(&store, SERVER, None, "kept-token".into()).unwrap();
        let got = bounded_in(Duration::from_secs(1), move || get_in(&store, SERVER, None))
            .await
            .unwrap();
        assert_eq!(got.as_deref(), Some("kept-token"));
    }

    #[test]
    fn the_keychain_bound_is_whole_seconds_from_1_to_600() {
        // The env is process-wide: this is the one test that sets it.
        for (v, want) in [
            ("", Some(10)),
            ("1", Some(1)),
            ("600", Some(600)),
            ("0", None),
            ("601", None),
            ("x", None),
        ] {
            unsafe { std::env::set_var(KEYCHAIN_TIMEOUT_ENV, v) };
            assert_eq!(keychain_timeout().ok().map(|d| d.as_secs()), want, "{v:?}");
        }
        unsafe { std::env::remove_var(KEYCHAIN_TIMEOUT_ENV) };
    }
}
