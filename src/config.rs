//! The per-user config file: the profiles, each a server, workspace and
//! instance, and the active one (carbon-scm ADR-0011). The top-level keys
//! are the `default` profile; any other lives in `[profiles.<name>]`. A token
//! never goes in it (ADR-0002 D4); a file that tries is refused.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow, bail};
use serde::{Deserialize, Serialize};

use crate::auth::{DEFAULT_PROFILE, check_profile};

/// Overrides the config file's location.
pub const CONFIG_ENV: &str = "CARBON_CONFIG";

/// One profile's settings.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Settings {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub server: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instance: Option<String>,
}

#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    /// The profile used when neither `--profile` nor `CARBON_PROFILE` names one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub server: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instance: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub profiles: BTreeMap<String, Settings>,
}

/// The refusal for a chosen profile that was never made (ADR-0011 D4).
pub fn no_profile(name: &str) -> String {
    format!(
        "No profile `{name}`. Create it with `carbon config profiles create {name}`, or sign in with `carbon --profile {name} auth login`."
    )
}

impl Config {
    /// Every profile's name: `default` first, then the others in order.
    pub fn names(&self) -> Vec<String> {
        std::iter::once(DEFAULT_PROFILE.to_string())
            .chain(self.profiles.keys().cloned())
            .collect()
    }

    /// The active profile: the config's `active`, else `default`.
    pub fn active(&self) -> &str {
        self.active.as_deref().unwrap_or(DEFAULT_PROFILE)
    }

    /// The profile a command acts as: the one named by `--profile` or
    /// `CARBON_PROFILE` (clap merges the two), else the active one.
    pub fn chosen(&self, named: Option<&str>) -> String {
        named
            .filter(|n| !n.is_empty())
            .unwrap_or(self.active())
            .to_string()
    }

    pub fn exists(&self, name: &str) -> bool {
        name == DEFAULT_PROFILE || self.profiles.contains_key(name)
    }

    /// A profile's own settings; a named profile never reads the default's.
    pub fn settings(&self, name: &str) -> Option<Settings> {
        if name == DEFAULT_PROFILE {
            Some(Settings {
                server: self.server.clone(),
                workspace: self.workspace.clone(),
                instance: self.instance.clone(),
            })
        } else {
            self.profiles.get(name).cloned()
        }
    }

    /// A profile's settings, refused when it was never made.
    pub fn require(&self, name: &str) -> Result<Settings> {
        self.settings(name).ok_or_else(|| anyhow!(no_profile(name)))
    }

    fn put(&mut self, name: &str, s: Settings) {
        if name == DEFAULT_PROFILE {
            self.server = s.server;
            self.workspace = s.workspace;
            self.instance = s.instance;
        } else {
            self.profiles.insert(name.to_string(), s);
        }
    }

    /// Make a profile; refused for `default` and for one that exists.
    pub fn create(&mut self, name: &str, s: Settings) -> Result<()> {
        check_profile(name)?;
        if self.exists(name) {
            bail!("the profile `{name}` already exists");
        }
        self.profiles.insert(name.to_string(), s);
        Ok(())
    }

    /// Make a profile the active one; `default` clears `active`.
    pub fn activate(&mut self, name: &str) -> Result<()> {
        self.require(name)?;
        self.active = (name != DEFAULT_PROFILE).then(|| name.to_string());
        Ok(())
    }

    /// Drop a profile's settings, and `active` if it named it.
    pub fn delete(&mut self, name: &str) -> Result<()> {
        if name == DEFAULT_PROFILE {
            bail!("The default profile cannot be deleted; sign it out with `carbon auth logout`.");
        }
        if self.profiles.remove(name).is_none() {
            bail!(no_profile(name));
        }
        if self.active.as_deref() == Some(name) {
            self.active = None;
        }
        Ok(())
    }

    /// Set (or with `None`, clear) one key of a profile.
    pub fn set_key(&mut self, profile: &str, key: &str, value: Option<String>) -> Result<()> {
        let mut s = self.require(profile)?;
        match key {
            "server" => s.server = value.map(|v| crate::mcp::normalize_server(&v)),
            "workspace" => s.workspace = value,
            "instance" => s.instance = value,
            "token" => bail!(
                "a token is never written to the config file; use `carbon auth login` or CARBON_TOKEN"
            ),
            other => {
                bail!("unknown config key `{other}`; the keys are server, workspace and instance")
            }
        }
        self.put(profile, s);
        Ok(())
    }

    fn check(&self) -> Result<()> {
        for name in self.profiles.keys() {
            if name == DEFAULT_PROFILE {
                bail!(
                    "`[profiles.default]` is refused: the default profile is the top-level server, workspace and instance"
                );
            }
            check_profile(name).with_context(|| format!("in `[profiles.{name}]`"))?;
        }
        if let Some(a) = self.active.as_deref().filter(|a| !self.exists(a)) {
            bail!("`active = \"{a}\"` names no profile; add `[profiles.{a}]` or remove `active`");
        }
        Ok(())
    }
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
    let c: Config = toml::from_str(text).map_err(|e| {
        anyhow!(
            "{e}\nThe config holds `active`, `server`, `workspace`, `instance` and `[profiles.<name>]` tables of `server`, `workspace` and `instance` only; a token never goes in a file (use `carbon auth login` or CARBON_TOKEN)."
        )
    })?;
    c.check()?;
    Ok(c)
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
        let e = parse("[profiles.a]\ntoken = \"abc\"\n")
            .unwrap_err()
            .to_string();
        assert!(e.contains("a token never goes in a file"), "{e}");
        let mut c = Config::default();
        assert!(c.set_key("default", "token", Some("x".into())).is_err());
    }

    #[test]
    fn round_trips() {
        let dir = std::env::temp_dir().join(format!("carbon-config-test-{}", std::process::id()));
        let path = dir.join("config.toml");
        let mut c = Config::default();
        c.set_key("default", "workspace", Some("abc".into()))
            .unwrap();
        c.create("agent-a", Settings::default()).unwrap();
        c.set_key("agent-a", "workspace", Some("w-a".into()))
            .unwrap();
        c.activate("agent-a").unwrap();
        save(&path, &c).unwrap();
        assert_eq!(load(Some(&path)).unwrap(), c);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_file_from_before_profiles_is_the_default_profile_unchanged() {
        let text = "server = \"https://x/api/mcp\"\nworkspace = \"ws\"\n";
        let c = parse(text).unwrap();
        assert_eq!(c.names(), ["default"]);
        assert_eq!(c.active(), "default");
        assert_eq!(
            c.settings("default").unwrap().workspace.as_deref(),
            Some("ws")
        );
        let written = toml::to_string_pretty(&c).unwrap();
        assert!(
            !written.contains("profiles") && !written.contains("active"),
            "{written}"
        );
        assert_eq!(parse(&written).unwrap(), c);
    }

    #[test]
    fn profiles_and_the_active_one_are_read() {
        let c = parse(
            "active = \"agent-a\"\nworkspace = \"w-default\"\n\n[profiles.agent-a]\nworkspace = \"w-a\"\n\n[profiles.release]\nserver = \"https://r/api/mcp\"\n",
        )
        .unwrap();
        assert_eq!(c.names(), ["default", "agent-a", "release"]);
        assert_eq!(c.chosen(None), "agent-a");
        assert_eq!(c.chosen(Some("release")), "release");
        assert_eq!(c.chosen(Some("default")), "default");
        // A named profile never reads the default profile's values.
        assert_eq!(c.settings("release").unwrap().workspace, None);
        assert_eq!(
            c.settings("agent-a").unwrap().workspace.as_deref(),
            Some("w-a")
        );
    }

    #[test]
    fn refuses_a_default_table_an_active_naming_no_profile_and_a_bad_name() {
        let e = parse("[profiles.default]\n").unwrap_err().to_string();
        assert!(e.contains("[profiles.default]"), "{e}");
        let e = parse("active = \"ghost\"\n").unwrap_err().to_string();
        assert!(e.contains("names no profile"), "{e}");
        let e = format!("{:#}", parse("[profiles.Bad]\n").unwrap_err());
        assert!(
            e.contains("A profile name is 1 to 32 lowercase letters, digits and dashes."),
            "{e}"
        );
    }

    #[test]
    fn a_profile_never_made_is_refused() {
        let c = Config::default();
        assert_eq!(
            c.require("ghost").unwrap_err().to_string(),
            "No profile `ghost`. Create it with `carbon config profiles create ghost`, or sign in with `carbon --profile ghost auth login`."
        );
        assert!(c.require("default").is_ok());
    }

    #[test]
    fn create_activate_and_delete() {
        let mut c = Config::default();
        c.create("agent-a", Settings::default()).unwrap();
        assert!(
            c.create("agent-a", Settings::default())
                .unwrap_err()
                .to_string()
                .contains("already exists")
        );
        assert!(c.create("default", Settings::default()).is_err());
        c.activate("agent-a").unwrap();
        assert_eq!(c.active.as_deref(), Some("agent-a"));
        c.activate("default").unwrap();
        assert_eq!(c.active, None);
        c.activate("agent-a").unwrap();
        assert_eq!(
            c.delete("default").unwrap_err().to_string(),
            "The default profile cannot be deleted; sign it out with `carbon auth logout`."
        );
        c.delete("agent-a").unwrap();
        assert!(c.profiles.is_empty());
        assert_eq!(c.active, None, "deleting the active profile clears active");
        assert!(c.delete("agent-a").is_err());
    }
}
