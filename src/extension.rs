//! Extensions: `carbon <name> [args...]`, where `<name>` is not a built-in
//! command, runs the program `carbon-<name>` found on `PATH`, as git and
//! cargo do (ADR-0009 D6). It gets the remaining arguments unchanged, the
//! inherited stdin, stdout and stderr, and the environment of `carbon exec`;
//! its exit code is carbon's. A built-in command always wins, because the
//! parser matches built-ins before it hands anything to an extension.
//!
//! carbon defines no plugin interface beyond this: an extension is any
//! program, in any language, and carbon promises nothing about what it does.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use clap::CommandFactory;

/// The prefix every extension's file name starts with.
pub const PREFIX: &str = "carbon-";

/// The `PATH` this process was given.
pub fn path_var() -> Option<OsString> {
    std::env::var_os("PATH")
}

/// Whether `name` can name an extension: one non-empty path segment that
/// does not start with `-`.
fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && !name.starts_with('-')
        && !name.contains(['/', '\\'])
        && name != "."
        && name != ".."
}

/// The file names `carbon-<name>` may take on this platform.
fn candidates(name: &str) -> Vec<String> {
    let base = format!("{PREFIX}{name}");
    if cfg!(windows) {
        let exts = std::env::var("PATHEXT").unwrap_or_else(|_| ".COM;.EXE;.BAT;.CMD".into());
        let mut out: Vec<String> = exts
            .split(';')
            .filter(|e| !e.is_empty())
            .map(|e| format!("{base}{}", e.to_ascii_lowercase()))
            .collect();
        out.push(base);
        out
    } else {
        vec![base]
    }
}

#[cfg(unix)]
fn is_executable(p: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt as _;
    p.metadata()
        .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}

#[cfg(not(unix))]
fn is_executable(p: &Path) -> bool {
    p.is_file()
}

/// The first `carbon-<name>` on `path`, in `PATH` order; none for a built-in
/// command's name, which no extension can shadow.
pub fn find(name: &str, path: Option<&std::ffi::OsStr>) -> Option<PathBuf> {
    if !valid_name(name) || builtins().iter().any(|b| b == name) {
        return None;
    }
    let path = path?;
    for dir in std::env::split_paths(path) {
        for file in candidates(name) {
            let p = dir.join(file);
            if is_executable(&p) {
                return Some(p);
            }
        }
    }
    None
}

/// The file name of `carbon-<name>` as a release packages it.
fn program(name: &str) -> String {
    format!("{PREFIX}{name}{}", std::env::consts::EXE_SUFFIX)
}

/// The extensions this carbon's release carries that are neither beside
/// `carbon`, the file at that path, nor on `PATH`: a carbon installed without
/// them, by cargo or by a `carbon upgrade` that replaced `carbon` alone.
pub fn missing(carbon: &Path) -> Vec<String> {
    let path = path_var();
    crate::release::carried()
        .into_iter()
        .filter(|name| {
            !carbon.with_file_name(program(name)).is_file() && find(name, path.as_deref()).is_none()
        })
        .collect()
}

/// Whether `carbon <name>` runs the program at `file`: the first on `PATH`.
pub fn runs(name: &str, file: &Path) -> bool {
    let real = |p: &Path| std::fs::canonicalize(p).ok();
    find(name, path_var().as_deref())
        .is_some_and(|found| real(&found).is_some() && real(&found) == real(file))
}

/// What to do when nothing on `PATH` answers `carbon <name>` and this
/// carbon's release carries `carbon-<name>`; none for any other name.
pub fn hint(name: &str) -> Option<String> {
    if !crate::release::carried().iter().any(|n| n == name) {
        return None;
    }
    let beside = std::env::current_exe()
        .map(|exe| std::fs::canonicalize(&exe).unwrap_or(exe))
        .map(|exe| exe.with_file_name(program(name)))
        .ok()
        .filter(|p| p.is_file());
    Some(match beside {
        Some(p) => format!(
            "hint: {} is installed, but its folder is not on PATH: add it to PATH",
            p.display()
        ),
        None => format!(
            "hint: `carbon {name}` runs the program carbon-{name}, which carbon {}'s release carries: `carbon upgrade` installs it beside carbon",
            env!("CARGO_PKG_VERSION")
        ),
    })
}

/// Every built-in command's name and alias.
pub fn builtins() -> Vec<String> {
    let mut out = vec!["help".to_string()];
    for c in crate::cli::Cli::command().get_subcommands() {
        out.push(c.get_name().to_string());
        out.extend(c.get_all_aliases().map(str::to_string));
    }
    out
}

/// Every extension on `path`: (name, file), sorted by name, the first in
/// `PATH` order for each name, without names a built-in command takes.
pub fn list(path: Option<&std::ffi::OsStr>) -> Vec<(String, PathBuf)> {
    let Some(path) = path else {
        return Vec::new();
    };
    let builtins = builtins();
    let mut found: std::collections::BTreeMap<String, PathBuf> = Default::default();
    for dir in std::env::split_paths(path) {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for e in entries.flatten() {
            let file = e.file_name();
            let Some(file) = file.to_str() else { continue };
            let Some(rest) = file.strip_prefix(PREFIX) else {
                continue;
            };
            let name = if cfg!(windows) {
                rest.rsplit_once('.').map_or(rest, |(n, _)| n)
            } else {
                rest
            };
            if !valid_name(name) || builtins.iter().any(|b| b == name) || found.contains_key(name) {
                continue;
            }
            let p = e.path();
            if is_executable(&p) {
                found.insert(name.to_string(), p);
            }
        }
    }
    found.into_iter().collect()
}

/// The parser's own error for an unknown command, as carbon gave it before
/// extensions: `unrecognized subcommand`, the closest built-in when one is
/// close (the parser's rule: Jaro similarity above 0.7), and the usage.
pub fn unknown_command_error(name: &str) -> clap::Error {
    use clap::error::{ContextKind, ContextValue, ErrorKind};
    let mut cmd = crate::cli::Cli::command();
    let mut close: Vec<(f64, String)> = cmd
        .get_subcommands()
        .filter(|c| !c.is_hide_set())
        .map(|c| c.get_name().to_string())
        .chain(std::iter::once("help".to_string()))
        .map(|c| (strsim::jaro(name, &c), c))
        .filter(|(score, _)| *score > 0.7)
        .collect();
    close.sort_by(|a, b| a.0.total_cmp(&b.0));
    let usage = cmd.render_usage();
    let mut e = clap::Error::new(ErrorKind::InvalidSubcommand).with_cmd(&cmd);
    e.insert(
        ContextKind::InvalidSubcommand,
        ContextValue::String(name.to_string()),
    );
    if let Some((_, best)) = close.pop() {
        e.insert(
            ContextKind::SuggestedSubcommand,
            ContextValue::Strings(vec![best]),
        );
    }
    e.insert(ContextKind::Usage, ContextValue::StyledStr(usage));
    e
}

/// The help section naming the extensions found.
pub fn help(found: &[(String, PathBuf)]) -> String {
    let mut s = String::from("Extensions (carbon-<name> on PATH, run as `carbon <name>`):\n");
    for (name, _) in found {
        s.push_str(&format!("  {name:<12} carbon-{name}\n"));
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_built_in_or_a_path_is_never_an_extension_name() {
        assert!(builtins().iter().any(|b| b == "exec"));
        assert!(builtins().iter().any(|b| b == "help"));
        for n in ["", "-x", "a/b", "..", "a\\b"] {
            assert!(!valid_name(n), "{n}");
        }
        assert!(valid_name("forge"));
    }
}
