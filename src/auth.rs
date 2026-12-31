//! Credentials (ADR-0002 D4, carbon-scm ADR-0008): a token comes from
//! `--token-stdin`, from `CARBON_TOKEN`, or from the OS keychain after
//! `carbon auth login`, which keeps either a pasted token or an OAuth grant
//! (refreshed here before it runs out). Neither is ever accepted as an
//! argument or printed. Where no desktop keychain can be relied on, a profile
//! keeps them in the file store instead (zaru ITEM-1069): one private file
//! per credential, encrypted with systemd-creds where it works.

use std::collections::BTreeMap;
use std::fmt;
use std::io::{BufRead, IsTerminal, Write as _};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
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
/// Set to `off` to never consult the OS keychain (useful in CI), or to
/// `file` to keep tokens in the file store instead.
pub const KEYRING_ENV: &str = "CARBON_KEYRING";
/// The file store's directory, in place of `<state dir>/carbon/tokens`.
pub const TOKEN_DIR_ENV: &str = "CARBON_TOKEN_DIR";
/// The systemd-creds program the file store encrypts with; `off` stores
/// plaintext files.
pub const SYSTEMD_CREDS_ENV: &str = "CARBON_SYSTEMD_CREDS";
/// The credential name every file store file is encrypted under.
const CREDS_NAME: &str = "carbon-token";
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
    /// A token in the file store (zaru ITEM-1069).
    File,
    /// An OAuth grant in the file store.
    FileOauth,
    None,
}

impl fmt::Display for TokenSource {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            TokenSource::Stdin => "stdin (--token-stdin)",
            TokenSource::Env => "the CARBON_TOKEN environment variable",
            TokenSource::Keychain => "the OS keychain",
            TokenSource::KeychainOauth => "the OS keychain (OAuth sign-in)",
            TokenSource::File => "the file store",
            TokenSource::FileOauth => "the file store (OAuth sign-in)",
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

/// Where a profile keeps its credentials (zaru ITEM-1069).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum StoreKind {
    /// The OS keychain.
    Keychain,
    /// The file store.
    File,
    /// None: `CARBON_KEYRING=off`.
    Off,
}

impl StoreKind {
    /// Its name in `--json` output and the config.
    pub fn name(self) -> &'static str {
        match self {
            StoreKind::Keychain => "keychain",
            StoreKind::File => "file",
            StoreKind::Off => "off",
        }
    }

    /// How a sentence names it.
    pub fn label(self) -> &'static str {
        match self {
            StoreKind::Keychain => "the OS keychain",
            StoreKind::File => "the file store",
            StoreKind::Off => "no store (CARBON_KEYRING=off)",
        }
    }
}

/// The store from `CARBON_KEYRING` (`env`), then the profile's `token_store`
/// (`configured`): `off` turns every store off, `file` picks the file store
/// whatever the profile says, and anything else leaves it to the profile,
/// whose default is the OS keychain. A keychain that fails never turns into
/// the file store by itself.
pub fn store_kind(env: Option<&str>, configured: Option<&str>) -> StoreKind {
    match env.unwrap_or("").trim().to_ascii_lowercase().as_str() {
        "off" | "0" | "false" | "no" | "none" => StoreKind::Off,
        "file" => StoreKind::File,
        _ => match configured {
            Some("file") => StoreKind::File,
            _ => StoreKind::Keychain,
        },
    }
}

static PROFILE_STORES: OnceLock<BTreeMap<String, String>> = OnceLock::new();

/// Each profile's configured `token_store`, set once from the config.
pub fn set_profile_stores(stores: BTreeMap<String, String>) {
    let _ = PROFILE_STORES.set(stores);
}

/// The store a profile's credentials are kept in.
pub fn store_of(profile: Option<&str>) -> StoreKind {
    let name = named(profile).unwrap_or(DEFAULT_PROFILE);
    let configured = PROFILE_STORES
        .get()
        .and_then(|m| m.get(name))
        .map(String::as_str);
    store_kind(std::env::var(KEYRING_ENV).ok().as_deref(), configured)
}

/// How the file store protects its files.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Protection {
    /// Encrypted with systemd-creds (the host key, or the TPM when present).
    SystemdCreds,
    /// Plaintext, readable by the user alone (mode 0600 on Unix).
    Plaintext,
}

impl Protection {
    pub fn name(self) -> &'static str {
        match self {
            Protection::SystemdCreds => "systemd-creds",
            Protection::Plaintext => "plaintext",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Protection::SystemdCreds => "encrypted with systemd-creds",
            Protection::Plaintext => "plaintext (mode 0600)",
        }
    }
}

/// The file store (zaru ITEM-1069): one file per keychain account, named by
/// a digest of it, in a directory only the user can enter. Each is written
/// whole to a temporary file and renamed into place, and encrypted with
/// systemd-creds where that works; a plaintext file is mode 0600.
pub struct FileStore {
    dir: PathBuf,
    creds: Option<PathBuf>,
}

fn sha256_hex(text: &str) -> String {
    use sha2::{Digest as _, Sha256};
    Sha256::digest(text.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// A credential's fingerprint: the first 16 hex digits of its SHA-256. It
/// tells two copies apart without showing either.
pub fn fingerprint(secret: &str) -> String {
    sha256_hex(secret)[..16].to_string()
}

fn run_creds(program: &Path, args: &[&str], input: &[u8]) -> Result<Vec<u8>> {
    let mut child = std::process::Command::new(program)
        .args(args)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .with_context(|| format!("could not run {}", program.display()))?;
    child
        .stdin
        .take()
        .ok_or_else(|| anyhow!("no stdin for {}", program.display()))?
        .write_all(input)?;
    let out = child.wait_with_output()?;
    if !out.status.success() {
        bail!(
            "{} {} failed: {}",
            program.display(),
            args.first().unwrap_or(&""),
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(out.stdout)
}

impl FileStore {
    /// A store in `dir`, encrypting with the systemd-creds program `creds`
    /// where it works.
    pub fn new(dir: PathBuf, creds: Option<PathBuf>) -> Self {
        FileStore { dir, creds }
    }

    /// This process's store: `CARBON_TOKEN_DIR`, else
    /// `<state dir>/carbon/tokens` (`$XDG_STATE_HOME/carbon/tokens` on
    /// Linux); `systemd-creds` on Unix unless `CARBON_SYSTEMD_CREDS` is
    /// `off` or names another program.
    pub fn from_env() -> Result<Self> {
        let dir = match std::env::var(TOKEN_DIR_ENV) {
            Ok(d) if !d.trim().is_empty() => PathBuf::from(d),
            _ => dirs::state_dir()
                .or_else(dirs::data_local_dir)
                .ok_or_else(|| {
                    anyhow!("no directory for the file store on this platform; set {TOKEN_DIR_ENV}")
                })?
                .join("carbon")
                .join("tokens"),
        };
        let creds = match std::env::var(SYSTEMD_CREDS_ENV) {
            Ok(v)
                if matches!(
                    v.trim().to_ascii_lowercase().as_str(),
                    "off" | "0" | "false" | "no" | "none"
                ) =>
            {
                None
            }
            Ok(v) if !v.trim().is_empty() => Some(PathBuf::from(v.trim())),
            _ => cfg!(unix).then(|| PathBuf::from("systemd-creds")),
        };
        Ok(FileStore::new(dir, creds))
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Whether a file written now is encrypted: systemd-creds is tried on a
    /// probe.
    pub fn protection(&self) -> Protection {
        match &self.creds {
            Some(p)
                if run_creds(p, &["encrypt", "--name=carbon-probe", "-", "-"], b"probe")
                    .is_ok() =>
            {
                Protection::SystemdCreds
            }
            _ => Protection::Plaintext,
        }
    }

    fn path(&self, account: &str, ext: &str) -> PathBuf {
        self.dir
            .join(format!("{}.{ext}", &sha256_hex(account)[..32]))
    }

    fn ensure_dir(&self) -> Result<()> {
        std::fs::create_dir_all(&self.dir)
            .with_context(|| format!("could not create {}", self.dir.display()))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(&self.dir, std::fs::Permissions::from_mode(0o700))
                .with_context(|| format!("could not make {} private", self.dir.display()))?;
        }
        Ok(())
    }

    /// Write `bytes` to `path` whole: a private temporary file, synced, then
    /// renamed over it.
    fn write_atomic(&self, path: &Path, bytes: &[u8]) -> Result<()> {
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let tmp = self.dir.join(format!(".{name}.{}.tmp", std::process::id()));
        let mut o = std::fs::OpenOptions::new();
        o.write(true).create(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt as _;
            o.mode(0o600);
        }
        let written = (|| -> Result<()> {
            let mut f = o.open(&tmp)?;
            f.write_all(bytes)?;
            f.sync_all()?;
            std::fs::rename(&tmp, path)?;
            Ok(())
        })();
        if written.is_err() {
            let _ = std::fs::remove_file(&tmp);
        }
        written.with_context(|| format!("could not write {}", path.display()))
    }

    fn remove(path: &Path) -> Result<bool> {
        match std::fs::remove_file(path) {
            Ok(()) => Ok(true),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
            Err(e) => Err(e).with_context(|| format!("could not remove {}", path.display())),
        }
    }

    fn record_of(account: &str, raw: &[u8], path: &Path) -> Result<Option<String>> {
        let v: serde_json::Value = serde_json::from_slice(raw)
            .with_context(|| format!("{} is not a carbon token file", path.display()))?;
        if v.get("account").and_then(|a| a.as_str()) != Some(account) {
            bail!("{} holds another credential", path.display());
        }
        Ok(v.get("secret").and_then(|s| s.as_str()).map(str::to_string))
    }
}

impl CredStore for FileStore {
    fn get(&self, account: &str) -> Result<Option<String>> {
        let cred = self.path(account, "cred");
        if cred.exists() {
            let Some(p) = &self.creds else {
                bail!(
                    "{} is encrypted with systemd-creds, and {SYSTEMD_CREDS_ENV} turns it off",
                    cred.display()
                );
            };
            let c = cred.to_string_lossy().into_owned();
            let name = format!("--name={CREDS_NAME}");
            let raw = run_creds(p, &["decrypt", &name, &c, "-"], b"")?;
            return Self::record_of(account, &raw, &cred);
        }
        let plain = self.path(account, "json");
        match std::fs::read(&plain) {
            Ok(raw) => Self::record_of(account, &raw, &plain),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e).with_context(|| format!("could not read {}", plain.display())),
        }
    }

    fn set(&self, account: &str, secret: &str) -> Result<()> {
        self.ensure_dir()?;
        let record = serde_json::json!({"account": account, "secret": secret}).to_string();
        let name = format!("--name={CREDS_NAME}");
        let sealed = self
            .creds
            .as_deref()
            .and_then(|p| run_creds(p, &["encrypt", &name, "-", "-"], record.as_bytes()).ok());
        let (cred, plain) = (self.path(account, "cred"), self.path(account, "json"));
        match sealed {
            Some(bytes) => {
                self.write_atomic(&cred, &bytes)?;
                Self::remove(&plain)?;
            }
            None => {
                self.write_atomic(&plain, record.as_bytes())?;
                Self::remove(&cred)?;
            }
        }
        Ok(())
    }

    fn delete(&self, account: &str) -> Result<bool> {
        let a = Self::remove(&self.path(account, "cred"))?;
        let b = Self::remove(&self.path(account, "json"))?;
        Ok(a || b)
    }
}

/// Move each account's credential from one store to another: written, read
/// back and its fingerprint checked, and only then removed from where it
/// was. Answers each account moved with its fingerprint.
fn move_accounts(
    from: &dyn CredStore,
    to: &dyn CredStore,
    accounts: &[String],
) -> Result<Vec<(String, String)>> {
    let mut moved = Vec::new();
    for a in accounts {
        let Some(secret) = from.get(a)? else { continue };
        to.set(a, &secret)?;
        let kept = to.get(a)?.map(|s| fingerprint(&s));
        if kept.as_deref() != Some(fingerprint(&secret).as_str()) {
            bail!(
                "the new store did not keep the credential of {a} as it was; it stays where it was"
            );
        }
        from.delete(a)?;
        moved.push((a.clone(), fingerprint(&secret)));
    }
    Ok(moved)
}

/// `carbon auth migrate --to <store>`: move a profile's sign-in and the token
/// it holds under a seat grant between the OS keychain and the file store,
/// each named session's with it (zaru ITEM-1065). Answers what moved, by
/// `sign_in`, `held` or `sessions` (the list of named sessions), with each
/// fingerprint.
pub async fn migrate(server: &str, profile: &str, to: StoreKind) -> Result<Vec<(String, String)>> {
    let (verb, from) = match to {
        StoreKind::File => ("reads", StoreKind::Keychain),
        StoreKind::Keychain => ("writes", StoreKind::File),
        StoreKind::Off => bail!("`auth migrate` moves tokens to `file` or `keychain`"),
    };
    if !keychain_enabled() {
        bail!(
            "`auth migrate --to {}` {verb} the OS keychain, and {KEYRING_ENV} turns it off; run it without {KEYRING_ENV}=off",
            to.name()
        );
    }
    let sign_in = account(server, Some(profile));
    if to == StoreKind::File {
        let first = sign_in.clone();
        bounded(move || OsKeychain.get(&first).map(|_| ()))
            .await
            .map_err(|e| keychain_unread(profile, e))?;
    }
    let index = sessions_account(server, profile);
    let file = FileStore::from_env()?;
    let (srv, prof) = (server.to_string(), profile.to_string());
    let (first, list) = (sign_in.clone(), index.clone());
    let moved = bounded(move || {
        let (src, dst): (&dyn CredStore, &dyn CredStore) = match from {
            StoreKind::Keychain => (&OsKeychain, &file),
            _ => (&file, &OsKeychain),
        };
        let mut accounts = vec![first, held_account(&srv, &prof, None)];
        for s in sessions_in(src, &srv, &prof)? {
            accounts.push(held_account(&srv, &prof, Some(&s)));
        }
        accounts.push(list);
        move_accounts(src, dst, &accounts)
    })
    .await?;
    Ok(moved
        .into_iter()
        .map(|(a, f)| {
            let what = if a == sign_in {
                "sign_in"
            } else if a == index {
                "sessions"
            } else {
                "held"
            };
            (what.to_string(), f)
        })
        .collect())
}

/// Why `auth migrate --to file` moved nothing, and what to run instead: the
/// file store needs nothing from a keychain that cannot be read (zaru
/// ITEM-2079).
fn keychain_unread(profile: &str, e: anyhow::Error) -> anyhow::Error {
    e.context(format!(
        "nothing was moved, because the OS keychain did not give the profile's tokens. To use the file store without them, run `carbon --profile {profile} config set token_store file`; a profile with a seat grant then takes a new token at its next call, and any other signs in again with `carbon --profile {profile} auth login`"
    ))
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

/// zaru ITEM-1065: a session name (`--session`, CARBON_SESSION) is 1 to 31
/// lowercase letters, digits and dashes, so `<profile>/<name>` stays within
/// a session label's 64 characters.
pub fn check_session(name: &str) -> Result<()> {
    let ok = !name.is_empty()
        && name.len() <= 31
        && name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-');
    if !ok {
        bail!(
            "the session {name:?} is refused. A session name is 1 to 31 lowercase letters, digits and dashes."
        );
    }
    Ok(())
}

/// The session label a grant-backed profile exchanges with (carbon-scm spec
/// R13.16): the profile's name, or `<profile>/<session>` for a named session.
pub fn session_label(profile: &str, session: Option<&str>) -> String {
    match session {
        Some(s) => format!("{profile}/{s}"),
        None => profile.to_string(),
    }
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
            "the OS keychain did not answer within {} s: it is locked, or its service is not answering, and is waiting on an unlock prompt no one can see here. Unlock it (on Linux, `gnome-keyring-daemon --replace --unlock` reads the keyring password on stdin; or sign in to a desktop session), then run carbon again. To keep tokens where no keychain can lock them, use the file store: set CARBON_KEYRING=file, or `token_store = \"file\"` for the profile (`carbon config set token_store file`), and once the keychain answers, `carbon auth migrate --to file` moves its tokens there. Without any store, pass the token in CARBON_TOKEN or with --token-stdin, and set CARBON_KEYRING=off.",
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

/// One call on a store: the OS keychain within its bound, or the file store.
async fn in_store<T: Send + 'static>(
    kind: StoreKind,
    f: impl FnOnce(&dyn CredStore) -> Result<T> + Send + 'static,
) -> Result<T> {
    match kind {
        StoreKind::Keychain => bounded(move || f(&OsKeychain)).await,
        StoreKind::File => {
            let store = FileStore::from_env()?;
            tokio::task::spawn_blocking(move || f(&store)).await?
        }
        StoreKind::Off => bail!("no token store is in use ({KEYRING_ENV}=off)"),
    }
}

/// What the profile's store holds for a server: a token or an OAuth grant.
pub async fn keychain_get(server: &str, profile: Option<&str>) -> Result<Option<Stored>> {
    let kind = store_of(profile);
    if kind == StoreKind::Off {
        return Ok(None);
    }
    let (server, profile) = (server.to_string(), profile.map(str::to_owned));
    in_store(kind, move |store| {
        Ok(match get_in(store, &server, profile.as_deref())? {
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
    let kind = store_of(profile);
    if kind == StoreKind::Off {
        bail!("the OS keychain is turned off ({KEYRING_ENV}); use CARBON_TOKEN instead");
    }
    let (server, profile) = (server.to_string(), profile.map(str::to_owned));
    in_store(kind, move |store| {
        put_in(store, &server, profile.as_deref(), secret)
    })
    .await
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
    let kind = store_of(profile);
    if kind == StoreKind::Off {
        bail!("the OS keychain is turned off ({KEYRING_ENV})");
    }
    let (server, profile) = (server.to_string(), profile.map(str::to_owned));
    in_store(kind, move |store| {
        delete_in(store, &server, profile.as_deref())
    })
    .await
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
    /// When the profile exchanges again ([`held_renew_at`]).
    pub renew_at: i64,
    /// The seat grant it was exchanged under (zaru ITEM-1041).
    pub grant: String,
    /// The seat the exchange answered (zaru ITEM-1064).
    pub seat: Option<String>,
    /// The session the exchange opened or resumed on that seat.
    pub session: Option<String>,
}

impl Held {
    /// Still good for a call: not yet time to exchange again.
    pub fn fresh(&self, now: i64) -> bool {
        now < self.renew_at
    }
}

/// The longest a held token's renewal is brought forward past its last
/// minute, in seconds.
const RENEW_SPREAD_SECS: i64 = 240;

/// How long a credential must still last to be exchanged as it is; one that
/// ends sooner is renewed first. The exchanged token ends with it, so this is
/// more than the earliest a held token is renewed (zaru ITEM-2079).
pub const EXCHANGE_SKEW_SECS: i64 = 60 + RENEW_SPREAD_SECS + 60;

/// When a token exchanged at `now` is exchanged again (zaru ITEM-2079): a
/// minute before its end, brought forward by a part of [`RENEW_SPREAD_SECS`]
/// that its own digest draws, so profiles whose tokens end together do not
/// renew together. A token that lives two minutes or less, or no longer than
/// the one it replaces (`before`, its end), ended early because its credential
/// ends then: exchanging again would answer the same end, so it is used until
/// its last seconds.
pub fn held_renew_at(token: &Token, expires_at: i64, now: i64, before: Option<i64>) -> i64 {
    const LAST_SECS: i64 = 5;
    let life = expires_at - now;
    if life <= 120 || before.is_some_and(|b| expires_at <= b + LAST_SECS) {
        return expires_at - LAST_SECS;
    }
    let draw = i64::from_str_radix(&sha256_hex(token.expose())[..4], 16).unwrap_or(0);
    expires_at - 60 - draw % (RENEW_SPREAD_SECS.min(life / 10) + 1)
}

/// The keychain account a grant-backed profile keeps its held token under,
/// one for the profile's own session and one for each named session
/// (zaru ITEM-1065).
pub fn held_account(server: &str, profile: &str, session: Option<&str>) -> String {
    match session {
        Some(s) => format!("{}#session={s}#exchanged", account(server, Some(profile))),
        None => format!("{}#exchanged", account(server, Some(profile))),
    }
}

/// The keychain account listing the named sessions a profile holds tokens
/// for, one a line, so removing the profile's held tokens finds them all.
fn sessions_account(server: &str, profile: &str) -> String {
    format!("{}#sessions", account(server, Some(profile)))
}

fn sessions_in(store: &dyn CredStore, server: &str, profile: &str) -> Result<Vec<String>> {
    Ok(store
        .get(&sessions_account(server, profile))?
        .map(|raw| {
            raw.lines()
                .map(str::trim)
                .filter(|l| check_session(l).is_ok())
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default())
}

fn held_get_in(
    store: &dyn CredStore,
    server: &str,
    profile: &str,
    session: Option<&str>,
    grant: &str,
) -> Result<Option<Held>> {
    Ok(store
        .get(&held_account(server, profile, session))?
        .and_then(|raw| held_from(&raw, grant)))
}

fn held_set_in(
    store: &dyn CredStore,
    server: &str,
    profile: &str,
    session: Option<&str>,
    held: &Held,
) -> Result<()> {
    if let Some(s) = session {
        let mut names = sessions_in(store, server, profile)?;
        if !names.iter().any(|n| n == s) {
            names.push(s.to_string());
            store.set(&sessions_account(server, profile), &names.join("\n"))?;
        }
    }
    store.set(&held_account(server, profile, session), &held_secret(held))
}

fn held_delete_in(
    store: &dyn CredStore,
    server: &str,
    profile: &str,
    session: Option<&str>,
) -> Result<bool> {
    let removed = store.delete(&held_account(server, profile, session))?;
    if let Some(s) = session {
        let names = sessions_in(store, server, profile)?;
        let rest: Vec<String> = names.iter().filter(|n| *n != s).cloned().collect();
        if rest.len() != names.len() {
            if rest.is_empty() {
                store.delete(&sessions_account(server, profile))?;
            } else {
                store.set(&sessions_account(server, profile), &rest.join("\n"))?;
            }
        }
    }
    Ok(removed)
}

/// Every held token of a profile: its own session's and each named one's.
fn held_delete_all_in(store: &dyn CredStore, server: &str, profile: &str) -> Result<bool> {
    let mut removed = store.delete(&held_account(server, profile, None))?;
    for s in sessions_in(store, server, profile)? {
        removed |= store.delete(&held_account(server, profile, Some(&s)))?;
    }
    store.delete(&sessions_account(server, profile))?;
    Ok(removed)
}

/// What the keychain keeps for a held token.
pub fn held_secret(held: &Held) -> String {
    serde_json::json!({
        "access_token": held.token.expose(),
        "expires_at": held.expires_at,
        "renew_at": held.renew_at,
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
    let expires_at = v.get("expires_at")?.as_i64()?;
    Some(Held {
        token: Token::new(v.get("access_token")?.as_str()?).ok()?,
        expires_at,
        renew_at: v
            .get("renew_at")
            .and_then(|x| x.as_i64())
            .unwrap_or(expires_at - 60),
        grant: kept.to_string(),
        seat: text("seat"),
        session: text("session"),
    })
}

/// The token a grant-backed profile holds under `grant`, if the keychain
/// has one. A keychain that is off, unreadable or holding something else,
/// or another grant's token, holds none: the profile then exchanges.
pub async fn held_get(
    server: &str,
    profile: &str,
    session: Option<&str>,
    grant: &str,
) -> Option<Held> {
    let kind = store_of(Some(profile));
    if kind == StoreKind::Off {
        return None;
    }
    let (server, profile, session, grant) = owned(server, profile, session, grant);
    in_store(kind, move |store| {
        held_get_in(store, &server, &profile, session.as_deref(), &grant)
    })
    .await
    .ok()?
}

fn owned(a: &str, b: &str, c: Option<&str>, d: &str) -> (String, String, Option<String>, String) {
    (
        a.to_string(),
        b.to_string(),
        c.map(str::to_owned),
        d.to_string(),
    )
}

/// Keep a grant-backed profile's exchanged token, and read it back. A store
/// that is off keeps nothing, as asked; one that refuses the token, or does
/// not answer it, is an error the caller says: the next invocation exchanges
/// again.
pub async fn held_set(
    server: &str,
    profile: &str,
    session: Option<&str>,
    held: &Held,
) -> Result<()> {
    let kind = store_of(Some(profile));
    if kind == StoreKind::Off {
        return Ok(());
    }
    let (server, profile, session, grant) = owned(server, profile, session, &held.grant);
    let held = held.clone();
    in_store(kind, move |store| {
        held_set_in(store, &server, &profile, session.as_deref(), &held)?;
        match held_get_in(store, &server, &profile, session.as_deref(), &grant)? {
            Some(back) if back.token == held.token => Ok(()),
            _ => bail!("it was written, and reading it back did not answer it"),
        }
    })
    .await
}

/// Drop the token a grant-backed profile holds for one session (its own,
/// or a named one); answers whether one was there.
pub async fn held_delete(server: &str, profile: &str, session: Option<&str>) -> bool {
    let kind = store_of(Some(profile));
    if kind == StoreKind::Off {
        return false;
    }
    let (server, profile, session, _) = owned(server, profile, session, "");
    matches!(
        in_store(kind, move |store| {
            held_delete_in(store, &server, &profile, session.as_deref())
        })
        .await,
        Ok(true)
    )
}

/// Drop every token a grant-backed profile holds: its own session's and
/// each named session's it kept; answers whether any was there.
pub async fn held_delete_all(server: &str, profile: &str) -> bool {
    let kind = store_of(Some(profile));
    if kind == StoreKind::Off {
        return false;
    }
    let (server, profile, _, _) = owned(server, profile, None, "");
    matches!(
        in_store(kind, move |store| held_delete_all_in(
            store, &server, &profile
        ))
        .await,
        Ok(true)
    )
}

/// How long a process waits for another to renew a credential they share:
/// longer than a slow server takes to answer.
const RENEW_WAIT: Duration = Duration::from_secs(180);

/// Held while this process renews the credential an account keeps, so the
/// processes sharing it renew it once (zaru ITEM-1746). The operating system
/// releases it when the file closes, a killed process's included.
pub struct RenewLock {
    _file: std::fs::File,
}

/// Wait to be the one process renewing `account`'s credential. Whoever holds
/// the lock reads the store again before renewing: another process may have
/// done it. None where nothing is stored or the lock cannot be kept: the
/// renewal then goes ahead without it. After [`RENEW_WAIT`] it is an error:
/// going ahead would renew beside the process that still does, and each
/// renewal ends the one before (zaru ITEM-2079).
pub async fn renew_lock(profile: Option<&str>, account: &str) -> Result<Option<RenewLock>> {
    if store_of(profile) == StoreKind::Off {
        return Ok(None);
    }
    match lock_file(account) {
        Some(file) => lock_within(file, RENEW_WAIT).await,
        None => Ok(None),
    }
}

fn lock_file(account: &str) -> Option<std::fs::File> {
    let store = FileStore::from_env().ok()?;
    store.ensure_dir().ok()?;
    let mut o = std::fs::OpenOptions::new();
    o.write(true).create(true).truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        o.mode(0o600);
    }
    o.open(store.path(account, "lock")).ok()
}

async fn lock_within(file: std::fs::File, wait: Duration) -> Result<Option<RenewLock>> {
    let until = std::time::Instant::now() + wait;
    loop {
        match file.try_lock() {
            Ok(()) => return Ok(Some(RenewLock { _file: file })),
            Err(std::fs::TryLockError::WouldBlock) if std::time::Instant::now() < until => {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            Err(std::fs::TryLockError::WouldBlock) => bail!(
                "another carbon process has been renewing the credential this call needs for {} seconds; the call was not sent. Try again.",
                wait.as_secs()
            ),
            Err(_) => return Ok(None),
        }
    }
}

/// Refresh the profile's sign-in, unless another process just has: it then
/// has more than `left` seconds. Its refresh token works once: two processes
/// presenting it are a replay, which ends the whole sign-in.
async fn refresh_shared(
    server: &str,
    profile: Option<&str>,
    held: crate::oauth::Grant,
    left: i64,
) -> Result<crate::oauth::Grant> {
    let _one = renew_lock(profile, &account(server, profile)).await?;
    let grant = match keychain_get(server, profile).await? {
        Some(Stored::Oauth(now_kept)) => now_kept,
        _ => held,
    };
    if !grant.ends_within(left, crate::oauth::now()) {
        return Ok(grant);
    }
    let http = crate::oauth::http()?;
    let fresh = crate::oauth::refresh(&http, &grant).await.map_err(|e| {
        anyhow!("Your sign-in to {server} has expired; run `carbon auth login`. ({e:#})")
    })?;
    keychain_set_grant(server, profile, &fresh).await?;
    Ok(fresh)
}

/// Resolve the token for one invocation: `--token-stdin`, then
/// `CARBON_TOKEN`, then the keychain.
pub async fn resolve(server: &str, profile: Option<&str>, token_stdin: bool) -> Result<Resolved> {
    resolve_lasting(
        server,
        profile,
        token_stdin,
        crate::oauth::REFRESH_SKEW_SECS,
    )
    .await
}

/// [`resolve`], with a sign-in that has `left` seconds or less renewed first.
/// A renewal that fails before the sign-in's last minute leaves it in use.
pub async fn resolve_lasting(
    server: &str,
    profile: Option<&str>,
    token_stdin: bool,
    left: i64,
) -> Result<Resolved> {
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
    let in_file = store_of(profile) == StoreKind::File;
    Ok(match keychain_get(server, profile).await {
        Ok(Some(Stored::Token(token))) => Resolved {
            token: Some(token),
            source: if in_file {
                TokenSource::File
            } else {
                TokenSource::Keychain
            },
            keychain_error: None,
            oauth_expires_at: None,
        },
        Ok(Some(Stored::Oauth(grant))) => {
            let grant = if grant.ends_within(left, crate::oauth::now()) {
                match refresh_shared(server, profile, grant.clone(), left).await {
                    Ok(renewed) => renewed,
                    Err(_)
                        if !grant
                            .ends_within(crate::oauth::REFRESH_SKEW_SECS, crate::oauth::now()) =>
                    {
                        grant
                    }
                    Err(e) => return Err(e),
                }
            } else {
                grant
            };
            Resolved {
                token: Some(Token::new(&grant.access_token)?),
                source: if in_file {
                    TokenSource::FileOauth
                } else {
                    TokenSource::KeychainOauth
                },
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
            super::held_account("https://h.example/api/mcp/", "worker-5", None),
            "https://h.example/api/mcp#profile=worker-5#exchanged"
        );
        // zaru ITEM-1065: a named session holds its own token.
        assert_eq!(
            super::held_account("https://h.example/api/mcp/", "worker-5", Some("w-renew")),
            "https://h.example/api/mcp#profile=worker-5#session=w-renew#exchanged"
        );
        // A token kept before its renewal time was: a minute of margin.
        let kept = r#"{"access_token":"t","expires_at":1000,"grant":"g"}"#;
        let held = super::held_from(kept, "g").unwrap();
        assert!(held.fresh(939));
        assert!(!held.fresh(940));
    }

    // zaru ITEM-2079: tokens that end together renew apart, each before the
    // credential's own renewal margin; one that cannot be made longer is used
    // to its end.
    #[test]
    fn held_tokens_renew_apart_and_only_when_that_gains_time() {
        let at = |t: &str, end: i64, before: Option<i64>| {
            super::held_renew_at(&super::Token::new(t).unwrap(), end, 0, before)
        };
        let drawn: std::collections::BTreeSet<i64> =
            (0..50).map(|n| at(&format!("t-{n}"), 3600, None)).collect();
        assert!(drawn.len() > 10, "{drawn:?}");
        assert!(drawn.iter().all(|r| (3300..=3540).contains(r)), "{drawn:?}");
        assert!(*drawn.first().unwrap() > 3600 - super::EXCHANGE_SKEW_SECS);
        assert_eq!(at("t", 3600, None), at("t", 3600, None));
        assert_eq!(at("t", 90, None), 85);
        assert_eq!(at("t", 250, Some(250)), 245);
        assert!(at("t", 3600, Some(250)) < 3595);
    }

    // zaru ITEM-2079: a process that cannot get the lock in time does not
    // renew beside the one that holds it.
    #[tokio::test]
    async fn a_lock_that_stays_held_stops_the_renewal() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("a.lock");
        let open = || {
            std::fs::OpenOptions::new()
                .write(true)
                .create(true)
                .truncate(false)
                .open(&path)
                .unwrap()
        };
        let wait = std::time::Duration::from_millis(120);
        let first = super::lock_within(open(), wait).await.unwrap();
        assert!(first.is_some());
        let e = match super::lock_within(open(), wait).await {
            Ok(_) => panic!("the lock was taken twice"),
            Err(e) => e.to_string(),
        };
        assert!(e.contains("the call was not sent"), "{e}");
        drop(first);
        assert!(super::lock_within(open(), wait).await.unwrap().is_some());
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
            renew_at: 900,
            grant: OLD.to_string(),
            seat: Some("worker-5".to_string()),
            session: Some("6f1c2a3b-0000-4000-8000-0000000000d4".to_string()),
        };
        let raw = super::held_secret(&held);
        let back = super::held_from(&raw, OLD).expect("taken under its own grant");
        assert_eq!(back.token.expose(), "t");
        assert_eq!(back.expires_at, 1000);
        assert_eq!(back.renew_at, 900);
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

    // ---- the file token store (zaru ITEM-1069)

    #[test]
    fn the_store_is_chosen_by_carbon_keyring_then_the_profile() {
        use super::StoreKind::*;
        assert_eq!(super::store_kind(None, None), Keychain);
        assert_eq!(super::store_kind(None, Some("keychain")), Keychain);
        assert_eq!(super::store_kind(Some(""), Some("file")), File);
        assert_eq!(super::store_kind(Some("file"), None), File);
        assert_eq!(super::store_kind(Some("FILE"), Some("keychain")), File);
        assert_eq!(super::store_kind(Some("off"), Some("file")), Off);
    }

    fn names_in(dir: &std::path::Path) -> Vec<String> {
        let mut v: Vec<String> = std::fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        v.sort();
        v
    }

    #[test]
    fn a_file_store_round_trips_privately_and_atomically() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("tokens");
        let s = super::FileStore::new(dir.clone(), None);
        assert_eq!(s.protection(), super::Protection::Plaintext);
        let (a, h) = (
            "https://h.example/api/mcp",
            "https://h.example/api/mcp#profile=w#exchanged",
        );
        assert_eq!(s.get(a).unwrap(), None);
        s.set(a, "sec1").unwrap();
        s.set(a, "sec2").unwrap();
        s.set(h, "held").unwrap();
        assert_eq!(s.get(a).unwrap().as_deref(), Some("sec2"));
        assert_eq!(s.get(h).unwrap().as_deref(), Some("held"));
        // One file per account, named by a digest: no server or profile in
        // a name, and no temporary file left behind.
        let names = names_in(&dir);
        assert_eq!(names.len(), 2, "{names:?}");
        assert!(
            names.iter().all(|n| n.ends_with(".json")
                && n.trim_end_matches(".json")
                    .chars()
                    .all(|c| c.is_ascii_hexdigit())),
            "{names:?}"
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode =
                |p: &std::path::Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode(&dir), 0o700);
            for n in &names {
                assert_eq!(mode(&dir.join(n)), 0o600, "{n}");
            }
        }
        assert!(s.delete(a).unwrap());
        assert!(!s.delete(a).unwrap());
        assert_eq!(s.get(a).unwrap(), None);
        assert_eq!(names_in(&dir).len(), 1);
    }

    #[cfg(unix)]
    fn fake_creds(dir: &std::path::Path, works: bool) -> std::path::PathBuf {
        use std::os::unix::fs::PermissionsExt as _;
        let p = dir.join(if works { "creds-ok" } else { "creds-broken" });
        let body = if works {
            r#"#!/bin/sh
# systemd-creds encrypt|decrypt --name=N IN OUT, "-" for stdin or stdout
op="$1"; in="$3"; out="$4"
if [ "$in" = - ]; then data="$(cat)"; else data="$(cat "$in")"; fi
case "$op" in
  encrypt) r="ENC:$(printf %s "$data" | base64 | tr -d '\n')" ;;
  decrypt) r="$(printf %s "$data" | sed 's/^ENC://' | base64 -d)" ;;
  *) exit 2 ;;
esac
if [ "$out" = - ]; then printf %s "$r"; else printf %s "$r" >"$out"; fi
"#
        } else {
            "#!/bin/sh\necho 'Failed to determine local credential host secret: Permission denied' >&2\nexit 1\n"
        };
        std::fs::write(&p, body).unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
        p
    }

    #[cfg(unix)]
    #[test]
    fn a_file_store_encrypts_with_systemd_creds_where_it_works() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("tokens");
        let s = super::FileStore::new(dir.clone(), Some(fake_creds(tmp.path(), true)));
        assert_eq!(s.protection(), super::Protection::SystemdCreds);
        s.set("https://h.example/api/mcp", "sec1").unwrap();
        assert_eq!(
            s.get("https://h.example/api/mcp").unwrap().as_deref(),
            Some("sec1")
        );
        let names = names_in(&dir);
        assert_eq!(names.len(), 1);
        assert!(names[0].ends_with(".cred"), "{names:?}");
        let raw = std::fs::read_to_string(dir.join(&names[0])).unwrap();
        assert!(raw.starts_with("ENC:") && !raw.contains("sec1"), "{raw}");

        // Where systemd-creds cannot encrypt, the store is plaintext and says so.
        let dir2 = tmp.path().join("tokens2");
        let s = super::FileStore::new(dir2.clone(), Some(fake_creds(tmp.path(), false)));
        assert_eq!(s.protection(), super::Protection::Plaintext);
        s.set("https://h.example/api/mcp", "sec1").unwrap();
        assert!(names_in(&dir2)[0].ends_with(".json"));
        assert_eq!(
            s.get("https://h.example/api/mcp").unwrap().as_deref(),
            Some("sec1")
        );
    }

    #[test]
    fn moving_accounts_moves_each_secret_with_its_fingerprint_and_leaves_none_behind() {
        let (from, to) = (MemStore::default(), MemStore::default());
        from.set("x", "s1").unwrap();
        from.set("x#exchanged", "s2").unwrap();
        let accounts = ["x".to_string(), "x#exchanged".to_string(), "z".to_string()];
        let moved = super::move_accounts(&from, &to, &accounts).unwrap();
        assert_eq!(
            moved,
            vec![
                ("x".to_string(), super::fingerprint("s1")),
                ("x#exchanged".to_string(), super::fingerprint("s2")),
            ]
        );
        assert_eq!(to.get("x").unwrap().as_deref(), Some("s1"));
        assert_eq!(to.get("x#exchanged").unwrap().as_deref(), Some("s2"));
        assert_eq!(from.get("x").unwrap(), None);
        assert_eq!(from.get("x#exchanged").unwrap(), None);
        let f = super::fingerprint("s1");
        assert_eq!(f.len(), 16);
        assert!(f.chars().all(|c| c.is_ascii_hexdigit()) && !f.contains("s1"));
    }

    /// zaru ITEM-2079: a keychain that cannot be read is no dead end for the
    /// move to files, and a stalled one stays known as stalled.
    #[test]
    fn a_move_from_a_keychain_that_cannot_be_read_says_what_to_run_instead() {
        let e = super::keychain_unread(
            "worker-5",
            anyhow!("the OS keychain could not be read: no answer"),
        );
        let m = format!("{e:#}");
        assert!(m.contains("nothing was moved"), "{m}");
        assert!(
            m.contains("`carbon --profile worker-5 config set token_store file`"),
            "{m}"
        );
        assert!(m.contains("`carbon --profile worker-5 auth login`"), "{m}");
        assert!(
            m.contains("the OS keychain could not be read: no answer"),
            "{m}"
        );

        let after = std::time::Duration::from_secs(10);
        let e = super::keychain_unread("default", anyhow!(super::KeychainStalled { after }));
        assert!(e.downcast_ref::<super::KeychainStalled>().is_some());
    }

    #[test]
    fn a_stalled_keychain_names_the_file_store_setting() {
        let m = super::KeychainStalled {
            after: std::time::Duration::from_secs(10),
        }
        .to_string();
        assert!(m.contains("CARBON_KEYRING=file"), "{m}");
        assert!(m.contains("token_store = \"file\""), "{m}");
        assert!(m.contains("carbon auth migrate --to file"), "{m}");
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

    /// zaru ITEM-1065: each named session's held token is its own entry,
    /// and removing the profile's held tokens removes every session's the
    /// profile kept, and the profile's own, and nothing of another profile.
    #[test]
    fn every_session_holds_its_own_token_and_all_go_with_the_profile() {
        let store = MemStore::default();
        let held = |t: &str| Held {
            token: Token::new(t).unwrap(),
            expires_at: 1000,
            renew_at: 940,
            grant: "g".to_string(),
            seat: None,
            session: None,
        };
        held_set_in(&store, SERVER, "worker-5", None, &held("own")).unwrap();
        held_set_in(&store, SERVER, "worker-5", Some("w-renew"), &held("renew")).unwrap();
        held_set_in(&store, SERVER, "worker-5", Some("w-api"), &held("api")).unwrap();
        held_set_in(&store, SERVER, "worker-5", Some("w-api"), &held("api-2")).unwrap();
        held_set_in(&store, SERVER, "other", Some("w-renew"), &held("other")).unwrap();
        let get = |p: &str, s: Option<&str>| {
            held_get_in(&store, SERVER, p, s, "g")
                .unwrap()
                .map(|h| h.token.expose().to_string())
        };
        assert_eq!(get("worker-5", None).as_deref(), Some("own"));
        assert_eq!(get("worker-5", Some("w-renew")).as_deref(), Some("renew"));
        assert_eq!(get("worker-5", Some("w-api")).as_deref(), Some("api-2"));
        // One session's logout leaves the others.
        assert!(held_delete_in(&store, SERVER, "worker-5", Some("w-renew")).unwrap());
        assert_eq!(get("worker-5", Some("w-renew")), None);
        assert_eq!(get("worker-5", Some("w-api")).as_deref(), Some("api-2"));
        held_set_in(&store, SERVER, "worker-5", Some("w-renew"), &held("renew")).unwrap();
        // The whole profile's: its own and every session's it kept.
        assert!(held_delete_all_in(&store, SERVER, "worker-5").unwrap());
        assert_eq!(get("worker-5", None), None);
        assert_eq!(get("worker-5", Some("w-renew")), None);
        assert_eq!(get("worker-5", Some("w-api")), None);
        assert_eq!(get("other", Some("w-renew")).as_deref(), Some("other"));
        assert!(!held_delete_all_in(&store, SERVER, "worker-5").unwrap());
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
