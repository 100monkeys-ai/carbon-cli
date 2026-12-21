//! The per-user config file: the profiles, each a server, workspace and
//! instance, and the active one (carbon-scm ADR-0011). The top-level keys
//! are the `default` profile; any other lives in `[profiles.<name>]`. A
//! grant-backed profile also names its seat grant and its via profile
//! (Carbon Forge ADR-0227 D5; spec R13.14). A token never goes in it
//! (ADR-0002 D4); a file that tries is refused.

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
    /// A grant-backed profile's seat grant: it acts on tokens exchanged under
    /// it, and holds no credential of its own.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub grant: Option<String>,
    /// The profile whose credential a grant-backed profile exchanges with;
    /// `default` when unset.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub via: Option<String>,
    /// A broker-backed profile's token broker: the Unix socket of the
    /// `carbon spawn` that started this child (Carbon Forge ADR-0234 D4.1).
    /// Each call asks it for the child's current token; the profile holds
    /// no credential of its own.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub broker: Option<String>,
    /// Where the profile keeps its credentials: `keychain` (the default) or
    /// `file` (zaru ITEM-1069). `CARBON_KEYRING` overrides it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token_store: Option<String>,
}

impl Settings {
    /// The via profile of a grant-backed profile.
    pub fn via(&self) -> &str {
        self.via.as_deref().unwrap_or(DEFAULT_PROFILE)
    }
}

/// A seat grant's id: a UUID in its 8-4-4-4-12 hex form.
pub fn is_grant_id(raw: &str) -> bool {
    let parts: Vec<&str> = raw.split('-').collect();
    parts.len() == 5
        && parts
            .iter()
            .zip([8, 4, 4, 4, 12])
            .all(|(p, n)| p.len() == n && p.chars().all(|c| c.is_ascii_hexdigit()))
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
    /// The default profile's token store.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token_store: Option<String>,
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
                token_store: self.token_store.clone(),
                ..Settings::default()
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
            self.token_store = s.token_store;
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
        self.check()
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
        if let Some((other, _)) = self
            .profiles
            .iter()
            .find(|(_, s)| s.grant.is_some() && s.via() == name)
        {
            bail!("the profile `{name}` is the via profile of `{other}`; delete `{other}` first");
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
            "grant" | "via" if profile == DEFAULT_PROFILE => bail!(
                "the default profile is never backed by a grant; make one with `carbon config profiles create <name> --grant <grant>`"
            ),
            "grant" => s.grant = value,
            "via" => s.via = value.filter(|v| v != DEFAULT_PROFILE),
            "token_store" => s.token_store = value,
            "token" => bail!(
                "a token is never written to the config file; use `carbon auth login` or CARBON_TOKEN"
            ),
            other => {
                bail!(
                    "unknown config key `{other}`; the keys are server, workspace, instance, grant, via and token_store"
                )
            }
        }
        self.put(profile, s);
        self.check()
    }

    fn check(&self) -> Result<()> {
        let stores = std::iter::once(("", self.token_store.as_deref())).chain(
            self.profiles
                .iter()
                .map(|(n, s)| (n.as_str(), s.token_store.as_deref())),
        );
        for (name, store) in stores {
            if let Some(t) = store.filter(|t| !matches!(*t, "keychain" | "file")) {
                let at = if name.is_empty() {
                    String::new()
                } else {
                    format!(" in `[profiles.{name}]`")
                };
                bail!(
                    "`token_store = \"{t}\"`{at} is refused: `token_store` is `keychain` or `file`"
                );
            }
        }
        for name in self.profiles.keys() {
            if name == DEFAULT_PROFILE {
                bail!(
                    "`[profiles.default]` is refused: the default profile is the top-level server, workspace and instance"
                );
            }
            check_profile(name).with_context(|| format!("in `[profiles.{name}]`"))?;
        }
        for (name, s) in &self.profiles {
            if let Some(g) = s.grant.as_deref().filter(|g| !is_grant_id(g)) {
                bail!("`grant = \"{g}\"` in `[profiles.{name}]` is not a seat grant's UUID");
            }
            if s.broker.is_some() && s.grant.is_some() {
                bail!(
                    "`broker` and `grant` in `[profiles.{name}]`: a spawned child's profile is backed by its broker alone"
                );
            }
            let Some(v) = s.via.as_deref() else { continue };
            if s.grant.is_none() {
                bail!(
                    "`via` without `grant` in `[profiles.{name}]`: only a grant-backed profile has a via profile"
                );
            }
            if v == name {
                bail!("`via = \"{v}\"` in `[profiles.{name}]` names the profile itself");
            }
            if !self.exists(v) {
                bail!("`via = \"{v}\"` in `[profiles.{name}]` names no profile");
            }
            if self.profiles.get(v).is_some_and(|p| p.grant.is_some()) {
                bail!(
                    "`via = \"{v}\"` in `[profiles.{name}]` is itself backed by a grant; a via profile signs in on its own"
                );
            }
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
            "{e}\nThe config holds `active`, `server`, `workspace`, `instance`, `token_store` and `[profiles.<name>]` tables of `server`, `workspace`, `instance`, `grant`, `via` and `token_store` only; a token never goes in a file (use `carbon auth login` or CARBON_TOKEN)."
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

    /// zaru ITEM-1069: each profile names its token store.
    #[test]
    fn token_store_is_keychain_or_file_per_profile() {
        let c =
            parse("token_store = \"file\"\n[profiles.w]\ntoken_store = \"keychain\"\n").unwrap();
        assert_eq!(
            c.settings(DEFAULT_PROFILE).unwrap().token_store.as_deref(),
            Some("file")
        );
        assert_eq!(
            c.settings("w").unwrap().token_store.as_deref(),
            Some("keychain")
        );
        let e = format!("{:#}", parse("token_store = \"disk\"\n").unwrap_err());
        assert!(e.contains("`token_store` is `keychain` or `file`"), "{e}");
        let mut c = Config::default();
        c.set_key(DEFAULT_PROFILE, "token_store", Some("file".into()))
            .unwrap();
        assert_eq!(c.token_store.as_deref(), Some("file"));
        assert!(
            c.set_key(DEFAULT_PROFILE, "token_store", Some("disk".into()))
                .is_err()
        );
    }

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
    fn a_grant_backed_profile_names_its_grant_and_via() {
        let g = "6f1c2a3b-0000-4000-8000-0000000000a1";
        let c = parse(&format!(
            "[profiles.w5]\ngrant = \"{g}\"\n\n[profiles.w6]\ngrant = \"{g}\"\nvia = \"me\"\n\n[profiles.me]\n"
        ))
        .unwrap();
        assert_eq!(c.settings("w5").unwrap().via(), "default");
        assert_eq!(c.settings("w6").unwrap().via(), "me");
        assert_eq!(c.settings("default").unwrap().grant, None);
        for (text, says) in [
            (format!("grant = \"{g}\"\n"), "unknown field `grant`"),
            (
                "[profiles.w]\ngrant = \"nope\"\n".to_string(),
                "not a seat grant's UUID",
            ),
            (
                "[profiles.w]\nvia = \"default\"\n".to_string(),
                "`via` without `grant`",
            ),
            (
                format!("[profiles.w]\ngrant = \"{g}\"\nvia = \"w\"\n"),
                "names the profile itself",
            ),
            (
                format!("[profiles.w]\ngrant = \"{g}\"\nvia = \"x\"\n"),
                "names no profile",
            ),
            (
                format!(
                    "[profiles.a]\ngrant = \"{g}\"\n\n[profiles.b]\ngrant = \"{g}\"\nvia = \"a\"\n"
                ),
                "is itself backed by a grant",
            ),
        ] {
            let e = format!("{:#}", parse(&text).unwrap_err());
            assert!(e.contains(says), "{text}: {e}");
        }
    }

    #[test]
    fn a_via_profile_outlives_no_grant_profile_and_the_default_takes_no_grant() {
        let g = "6f1c2a3b-0000-4000-8000-0000000000a1";
        let mut c = parse(&format!(
            "[profiles.me]\n\n[profiles.w5]\ngrant = \"{g}\"\nvia = \"me\"\n"
        ))
        .unwrap();
        let e = c.delete("me").unwrap_err().to_string();
        assert!(e.contains("the via profile of `w5`"), "{e}");
        assert!(c.set_key("default", "grant", Some(g.into())).is_err());
        assert!(c.set_key("w5", "via", Some("w5".into())).is_err());
        c.set_key("w5", "via", Some("default".into())).unwrap();
        assert_eq!(c.settings("w5").unwrap().via, None);
        c.delete("me").unwrap();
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
