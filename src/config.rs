//! The per-user config file: server, workspace and instance defaults only.
//! A token never goes in it (ADR-0002 D4); a file that tries is refused.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow, bail};
use serde::{Deserialize, Serialize};

/// Overrides the config file's location.
pub const CONFIG_ENV: &str = "CARBON_CONFIG";

#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub server: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instance: Option<String>,
}

/// `$CARBON_CONFIG`, else `<user config dir>/carbon/config.toml`.
pub fn default_path() -> Option<PathBuf> {
    if let Ok(p) = std::env::var(CONFIG_ENV) {
        if !p.is_empty() {
            return Some(PathBuf::from(p));
        }
    }
    dirs::config_dir().map(|d| d.join("carbon").join("config.toml"))
}

/// Parse a config file's text.
pub fn parse(text: &str) -> Result<Config> {
    toml::from_str(text).map_err(|e| {
        anyhow!(
            "{e}\nThe config holds `server`, `workspace` and `instance` only; a token never goes in a file (use `carbon auth login` or CARBON_TOKEN)."
        )
    })
}

/// Load the config; a missing file is the empty config.
pub fn load(path: Option<&Path>) -> Result<Config> {
    let Some(path) = path else {
        return Ok(Config::default());
    };
    match std::fs::read_to_string(path) {
        Ok(text) => parse(&text).with_context(|| format!("in {}", path.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Config::default()),
        Err(e) => Err(e).with_context(|| format!("could not read {}", path.display())),
    }
}

/// Write the config.
pub fn save(path: &Path, cfg: &Config) -> Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)
            .with_context(|| format!("could not create {}", dir.display()))?;
    }
    let text = toml::to_string_pretty(cfg)?;
    std::fs::write(path, text).with_context(|| format!("could not write {}", path.display()))
}

/// Set (or with `None`, clear) one key.
pub fn set_key(cfg: &mut Config, key: &str, value: Option<String>) -> Result<()> {
    match key {
        "server" => cfg.server = value.map(|v| crate::mcp::normalize_server(&v)),
        "workspace" => cfg.workspace = value,
        "instance" => cfg.instance = value,
        "token" => bail!(
            "a token is never written to the config file; use `carbon auth login` or CARBON_TOKEN"
        ),
        other => bail!("unknown config key `{other}`; the keys are server, workspace and instance"),
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_the_three_keys() {
        let c = parse("server = \"https://x/api/mcp\"\nworkspace = \"ws\"\n").unwrap();
        assert_eq!(c.server.as_deref(), Some("https://x/api/mcp"));
        assert_eq!(c.workspace.as_deref(), Some("ws"));
        assert_eq!(c.instance, None);
    }

    #[test]
    fn refuses_a_token_in_the_file() {
        let e = parse("token = \"abc\"\n").unwrap_err().to_string();
        assert!(e.contains("a token never goes in a file"), "{e}");
        let mut c = Config::default();
        assert!(set_key(&mut c, "token", Some("x".into())).is_err());
    }

    #[test]
    fn round_trips() {
        let dir = std::env::temp_dir().join(format!("carbon-config-test-{}", std::process::id()));
        let path = dir.join("config.toml");
        let mut c = Config::default();
        set_key(&mut c, "workspace", Some("abc".into())).unwrap();
        save(&path, &c).unwrap();
        assert_eq!(load(Some(&path)).unwrap(), c);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
