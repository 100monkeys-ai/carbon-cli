//! Credentials (ADR-0002 D4): a token comes from `--token-stdin`, from
//! `CARBON_TOKEN`, or from the OS keychain after `carbon auth login`. It is
//! never accepted as an argument, never printed, and never written to a plain
//! file by the CLI.

use std::fmt;
use std::io::{BufRead, IsTerminal};

use anyhow::{Context, Result, anyhow, bail};
use serde::Serialize;

/// The keychain service every token is stored under; the account is the server URL.
pub const KEYRING_SERVICE: &str = "carbon-cli";
/// Environment variable holding a token.
pub const TOKEN_ENV: &str = "CARBON_TOKEN";
/// Set to `off` to never consult the OS keychain (useful in CI).
pub const KEYRING_ENV: &str = "CARBON_KEYRING";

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
    None,
}

impl fmt::Display for TokenSource {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            TokenSource::Stdin => "stdin (--token-stdin)",
            TokenSource::Env => "the CARBON_TOKEN environment variable",
            TokenSource::Keychain => "the OS keychain",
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

/// The keychain account for a server: its URL without a trailing slash.
pub fn account(server: &str) -> String {
    server.trim().trim_end_matches('/').to_string()
}

fn entry(server: &str) -> Result<keyring::Entry> {
    keyring::Entry::new(KEYRING_SERVICE, &account(server))
        .map_err(|e| anyhow!("the OS keychain is not available: {e}"))
}

/// The token stored in the keychain for a server.
pub async fn keychain_get(server: &str) -> Result<Option<Token>> {
    if !keychain_enabled() {
        return Ok(None);
    }
    let server = server.to_string();
    tokio::task::spawn_blocking(move || match entry(&server)?.get_password() {
        Ok(p) => Ok(Some(Token::new(&p)?)),
        Err(keyring::Error::NoEntry) => Ok(None),
        Err(e) => Err(anyhow!("the OS keychain could not be read: {e}")),
    })
    .await?
}

/// Store a token in the keychain for a server.
pub async fn keychain_set(server: &str, token: &Token) -> Result<()> {
    if !keychain_enabled() {
        bail!("the OS keychain is turned off ({KEYRING_ENV}); use CARBON_TOKEN instead");
    }
    let server = server.to_string();
    let token = token.clone();
    tokio::task::spawn_blocking(move || {
        entry(&server)?
            .set_password(token.expose())
            .map_err(|e| anyhow!("the OS keychain refused the token: {e}"))
    })
    .await?
}

/// Remove a server's token from the keychain; answers whether one was there.
pub async fn keychain_delete(server: &str) -> Result<bool> {
    if !keychain_enabled() {
        bail!("the OS keychain is turned off ({KEYRING_ENV})");
    }
    let server = server.to_string();
    tokio::task::spawn_blocking(move || match entry(&server)?.delete_credential() {
        Ok(()) => Ok(true),
        Err(keyring::Error::NoEntry) => Ok(false),
        Err(e) => Err(anyhow!("the OS keychain could not remove the token: {e}")),
    })
    .await?
}

/// Resolve the token for one invocation: `--token-stdin`, then
/// `CARBON_TOKEN`, then the keychain.
pub async fn resolve(server: &str, token_stdin: bool) -> Result<Resolved> {
    if token_stdin {
        let token = read_token(&mut std::io::stdin().lock())?;
        return Ok(Resolved {
            token: Some(token),
            source: TokenSource::Stdin,
            keychain_error: None,
        });
    }
    if let Some(token) = from_env()? {
        return Ok(Resolved {
            token: Some(token),
            source: TokenSource::Env,
            keychain_error: None,
        });
    }
    Ok(match keychain_get(server).await {
        Ok(Some(token)) => Resolved {
            token: Some(token),
            source: TokenSource::Keychain,
            keychain_error: None,
        },
        Ok(None) => Resolved {
            token: None,
            source: TokenSource::None,
            keychain_error: None,
        },
        Err(e) => Resolved {
            token: None,
            source: TokenSource::None,
            keychain_error: Some(e.to_string()),
        },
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
    use super::*;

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

    #[test]
    fn account_drops_trailing_slash() {
        assert_eq!(
            account("https://carbonforge.dev/api/mcp/"),
            "https://carbonforge.dev/api/mcp"
        );
    }
}
