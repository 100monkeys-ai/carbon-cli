//! The CLI's own surface as one file, `cli-surface.json` (carbon-scm
//! ADR-0004, Update 2026-12-19 "upgrading, and comparing versions"): its
//! commands, their arguments and flags, the environment variables it reads
//! and sets, its exit codes, and the shape of each command's `--json`
//! output. `carbon reference --surface` prints it, and a test fails while the
//! file and the binary disagree. `carbon changes` compares two releases' files.
//!
//! The commands, arguments, flags and the parser's environment variables come
//! from the parser itself. The `--json` shapes cannot: they are declared in
//! [`OUTPUTS`], and a test fails when any command lacks a declaration. Where
//! the end-to-end tests run a command with `--json`, they check its output
//! against the declaration (`checked` in the file); the others are declared,
//! not checked.

use std::collections::{BTreeMap, BTreeSet};

use clap::{Arg, ArgAction, Command};
use serde_json::{Map, Value, json};

/// The surface file's format.
pub const FORMAT: &str = "carbon-cli-surface/1";

/// The exit codes, and what each means.
pub const EXIT_CODES: &[(u8, &str)] = &[
    (0, "success"),
    (1, "error"),
    (2, "usage: the command line could not be parsed"),
    (
        3,
        "a verification failed (a digest, manifest, seal, signature, catalog, an archive in conflict), or a comparison found a breaking change (`api diff`, `changes`)",
    ),
    (
        4,
        "stale_base: nothing was written, because what the write replaces changed since it was read; read it again and redo the change",
    ),
    (
        5,
        "base_required: nothing was written, because the write names no version it read; name it and send the write again",
    ),
    (
        75,
        "held: the server answered a notice to every caller in place of the result and carried nothing out; stdout holds the notice, and the same call may be sent again once it is closed",
    ),
];

/// Environment variables carbon reads besides those its parser names.
pub const READS_ENV: &[(&str, &str)] = &[
    ("CARBON_TOKEN", "the bearer token, ahead of the keychain"),
    (
        "CARBON_KEYRING",
        "`off` keeps carbon away from the OS keychain; `file` keeps tokens in the file store instead, whatever a profile's token_store says",
    ),
    (
        "CARBON_TOKEN_DIR",
        "the file store's directory; default `<state dir>/carbon/tokens` ($XDG_STATE_HOME/carbon/tokens on Linux)",
    ),
    (
        "CARBON_SYSTEMD_CREDS",
        "the systemd-creds program the file store encrypts with; `off` stores plaintext files (mode 0600)",
    ),
    (
        "CARBON_RATE_LIMIT_WAIT",
        "seconds one command may wait out the server's rate limit (HTTP 429) in all, and for its turn on a busy seat; 60 by default, 0 never waits",
    ),
    (
        "CARBON_KEYCHAIN_TIMEOUT",
        "seconds one OS keychain call may take before carbon stops, saying how to unlock it; 10 by default",
    ),
    ("CARBON_CONFIG", "the config file's path"),
    (
        "CARBON_CACHE_DIR",
        "the cache directory (version notices, kept MCP sessions and tool lists)",
    ),
    (
        "CARBON_SITE_URL",
        "the site serving the release index, API catalogs and CLI surfaces (default https://carbon-scm.com)",
    ),
];

/// Environment variables carbon sets for the command it runs (`exec`,
/// `spawn`, an extension).
pub const SETS_ENV: &[(&str, &str)] = &[
    (
        "CARBON_TOKEN",
        "exec, extensions: the token, for the child only",
    ),
    ("CARBON_SERVER", "exec, extensions: the server"),
    ("CARBON_PROFILE", "exec, extensions: the profile"),
    ("CARBON_WORKSPACE", "exec, extensions: the workspace"),
    ("CARBON_INSTANCE", "exec, extensions: the instance"),
    ("CARBON_TREE", "exec, extensions: the tree"),
    ("CARBON_CONFIG", "spawn: the child's own config file"),
    ("CARBON_MCP_CONFIG", "spawn: the child's MCP client config"),
    ("CARBON_SPAWN_DIR", "spawn: the child's private directory"),
    (
        "CARBON_USAGE_FILE",
        "spawn: the file the child's harness appends its usage to",
    ),
    ("CARBON_SEAT", "spawn: the child seat's label"),
];

/// Each command's `--json` output. One or more shapes, ` | ` between them
/// when a flag picks one:
///
/// - `tool:<name>`: the server tool's result, as the server answers it;
/// - `fields:a,b,c?`: an object with these top-level fields (`?`: may be absent);
/// - `items:a,b?`: an array of such objects;
/// - `none`: no JSON (bytes, or a child's own output).
///
/// The second element says whether the end-to-end tests check it.
pub const OUTPUTS: &[(&str, &str, bool)] = &[
    (
        "auth login",
        "fields:server,profile,stored,verified,store,kind?,expires_at?",
        false,
    ),
    ("auth logout", "fields:server,profile,removed", false),
    (
        "auth status",
        "fields:server,profile,workspace,token_source,keychain_error,oauth_expires_at,carbon,mcp_api,grant?,via?,server_mcp_api?,compat?,tools?,authenticated?,seat?,session?,session_label?,token_store,token_store_protection?",
        true,
    ),
    ("auth list", "fields:active,profiles", true),
    (
        "auth migrate",
        "fields:server,profile,to,moved,token_store_protection,dir,config",
        false,
    ),
    (
        "config show",
        "fields:profile,active,server,workspace,instance,grant,via",
        false,
    ),
    ("config path", "fields:path", false),
    (
        "config set",
        "fields:active?,server?,workspace?,instance?,profiles?",
        false,
    ),
    (
        "config unset",
        "fields:active?,server?,workspace?,instance?,profiles?",
        false,
    ),
    ("config profiles list", "fields:active,profiles", true),
    (
        "config profiles create",
        "fields:created,active,grant",
        false,
    ),
    ("config profiles activate", "fields:active", false),
    (
        "config profiles delete",
        "fields:deleted,signed_out,active",
        false,
    ),
    ("version", "fields:carbon,mcp_api,server?", true),
    (
        "upgrade",
        "fields:from,to,api_version,server_api_version,path,signed,installed,asset?,sha256?,extensions?",
        true,
    ),
    ("tools", "items:name,description?,inputSchema?", false),
    (
        "api catalog",
        "none | fields:file,api_version,server_version,protocol_version,tools,catalog_sha256",
        false,
    ),
    ("api verify", "fields:file,valid,failures,notes", false),
    (
        "api diff",
        "fields:file,same,file_sha256,server_sha256,file_api_version,server_api_version,added,removed,changed,other | fields:from,to,breaking,changes",
        true,
    ),
    (
        "changes",
        "fields:from,to,from_api_version,to_api_version,breaking,surface,api,notes",
        true,
    ),
    ("tree get", "tool:trees.get", true),
    ("tree grep", "tool:trees.grep", false),
    (
        "tree materialize",
        "fields:tree_id,path,dir,lane?,through?,composition_hash?,revision_id?,snapshot_id?,release?,base_revision_id?,manifest_sha256,manifest_verified,partial,files,executables,symlinks,bytes,skipped,notes,marker?,entries",
        false,
    ),
    ("tree fork", "tool:trees.fork", false),
    ("tree sync", "tool:trees.sync_from_upstream", true),
    (
        "materialize",
        "fields:tree_id,path,dir,lane?,through?,composition_hash?,revision_id?,snapshot_id?,release?,base_revision_id?,manifest_sha256,manifest_verified,partial,files,executables,symlinks,bytes,skipped,notes,marker?,entries",
        true,
    ),
    (
        "blob get",
        "none | fields:sha256,size,content_base64 | fields:sha256,size,written_to",
        false,
    ),
    ("patch", "tool:trees.apply_patch", true),
    ("lane list", "tool:lanes.list", false),
    ("lane create", "tool:lanes.create", false),
    ("lane get", "tool:lanes.get", false),
    ("lane diff", "tool:lanes.diff", false),
    ("lane conflicts", "tool:lanes.conflicts", false),
    ("lane resolve", "tool:lanes.resolve", true),
    ("lane review", "tool:lanes.conflicts", false),
    ("lane approve", "tool:lanes.approve", false),
    ("lane land", "tool:lanes.land", false),
    ("lane abandon", "tool:lanes.abandon", false),
    ("lane checkpoint", "tool:lanes.set_checkpoint", false),
    ("lane uncheckpoint", "tool:lanes.unset_checkpoint", false),
    ("clearance request", "tool:clearances.request", false),
    ("cut", "tool:snapshots.cut", false),
    ("cut notes", "tool:cuts.notes", false),
    ("cut prepare", "tool:snapshots.prepare", false),
    ("cut approve", "tool:snapshots.approve", false),
    (
        "cut status",
        "fields:name,snapshot_id,created_by,acted_as?,created_at,runs,deploys",
        false,
    ),
    ("cut list", "tool:cuts.list", false),
    ("release prepare", "tool:releases.prepare", false),
    ("release show", "tool:releases.get", false),
    ("release fix", "tool:trees.apply_patch", false),
    ("release make", "tool:releases.make", false),
    ("release abandon", "tool:releases.abandon", false),
    ("release list", "tool:releases.list", false),
    ("archive render", "tool:archives.render", false),
    ("archive prepare", "tool:archives.prepare", false),
    ("archive approve", "tool:archives.approve", false),
    ("archive pending", "tool:archives.pending", false),
    (
        "archive push",
        "tool:archives.push | fields:deploys,success",
        false,
    ),
    (
        "archive publish",
        "fields:published | fields:deploys,success",
        true,
    ),
    ("archive verify", "tool:archives.verify", false),
    (
        "archive deploy-status",
        "tool:archives.deploy_status | fields:deploys,success",
        true,
    ),
    (
        "seal verify",
        "fields:valid,checks,computed,not_verified",
        true,
    ),
    // Carbon SCM R13.25, R13.26: the seat reads.
    ("seats list", "tool:seats.list", true),
    ("seats get", "tool:seats.get", false),
    ("call", "tool:<the tool named>", true),
    ("exec", "none", false),
    ("spawn", "none", false),
    ("mcp proxy", "none", false),
    ("mcp caller", "none", false),
    ("mcp clear-copies", "fields:folder,deleted,failed", false),
];

/// One output shape, parsed from its declaration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Shape {
    Tool(String),
    Fields {
        required: BTreeSet<String>,
        optional: BTreeSet<String>,
    },
    Items {
        required: BTreeSet<String>,
        optional: BTreeSet<String>,
    },
    None,
}

fn field_sets(list: &str) -> (BTreeSet<String>, BTreeSet<String>) {
    let mut required = BTreeSet::new();
    let mut optional = BTreeSet::new();
    for f in list.split(',').map(str::trim).filter(|f| !f.is_empty()) {
        match f.strip_suffix('?') {
            Some(o) => optional.insert(o.to_string()),
            None => required.insert(f.to_string()),
        };
    }
    (required, optional)
}

/// Parse a declaration into its shapes.
pub fn shapes(spec: &str) -> Vec<Shape> {
    spec.split('|')
        .map(str::trim)
        .map(|s| {
            if let Some(t) = s.strip_prefix("tool:") {
                Shape::Tool(t.to_string())
            } else if let Some(f) = s.strip_prefix("fields:") {
                let (required, optional) = field_sets(f);
                Shape::Fields { required, optional }
            } else if let Some(f) = s.strip_prefix("items:") {
                let (required, optional) = field_sets(f);
                Shape::Items { required, optional }
            } else {
                Shape::None
            }
        })
        .collect()
}

/// The declaration of a command (its path without `carbon`).
pub fn output_of(path: &str) -> Option<(&'static str, bool)> {
    OUTPUTS
        .iter()
        .find(|(p, _, _)| *p == path)
        .map(|(_, s, c)| (*s, *c))
}

/// Whether a command's `--json` output fits one of its declared shapes. A
/// `tool:` shape is fitted by any JSON (it is the tool's result).
pub fn fits(spec: &str, out: &Value) -> bool {
    // An echoing test server answers `{"tool": <name>, ...}`: then the tool
    // must be one the declaration names.
    let echoed = out.get("tool").and_then(Value::as_str);
    let keys_fit = |obj: &Map<String, Value>, req: &BTreeSet<String>, opt: &BTreeSet<String>| {
        req.iter().all(|k| obj.contains_key(k))
            && obj.keys().all(|k| req.contains(k) || opt.contains(k))
    };
    shapes(spec).iter().any(|s| match s {
        Shape::Tool(t) => echoed.is_none_or(|e| e == t || t.starts_with('<')),
        Shape::Fields { required, optional } => out
            .as_object()
            .is_some_and(|o| keys_fit(o, required, optional)),
        Shape::Items { required, optional } => out.as_array().is_some_and(|a| {
            a.iter().all(|i| {
                i.as_object()
                    .is_some_and(|o| keys_fit(o, required, optional))
            })
        }),
        Shape::None => false,
    })
}

fn is_builtin(a: &Arg) -> bool {
    matches!(
        a.get_action(),
        ArgAction::Help | ArgAction::HelpShort | ArgAction::HelpLong | ArgAction::Version
    )
}

fn arg_json(a: &Arg) -> Value {
    let name = if a.is_positional() {
        let v = a
            .get_value_names()
            .and_then(|v| v.first().map(|s| s.to_string()))
            .unwrap_or_else(|| a.get_id().to_string().to_uppercase());
        format!("<{v}>")
    } else {
        format!("--{}", a.get_long().unwrap_or(a.get_id().as_str()))
    };
    let takes_value = a.get_num_args().is_none_or(|r| r.takes_values())
        && !matches!(
            a.get_action(),
            ArgAction::SetTrue | ArgAction::SetFalse | ArgAction::Count
        );
    let multiple = matches!(a.get_action(), ArgAction::Append | ArgAction::Count)
        || a.get_num_args().is_some_and(|r| r.max_values() > 1);
    let mut m = Map::new();
    m.insert("name".into(), json!(name));
    if let Some(s) = a.get_short() {
        m.insert("short".into(), json!(format!("-{s}")));
    }
    if let Some(e) = a.get_env() {
        m.insert("env".into(), json!(e.to_string_lossy()));
    }
    m.insert("required".into(), json!(a.is_required_set()));
    m.insert("takes_value".into(), json!(takes_value));
    m.insert("multiple".into(), json!(multiple));
    let values: Vec<String> = a
        .get_possible_values()
        .iter()
        .filter(|p| !p.is_hide_set())
        .map(|p| p.get_name().to_string())
        .collect();
    if !values.is_empty() {
        m.insert("values".into(), json!(values));
    }
    let flag = matches!(
        a.get_action(),
        ArgAction::SetTrue | ArgAction::SetFalse | ArgAction::Count
    );
    let defaults: Vec<String> = a
        .get_default_values()
        .iter()
        .map(|d| d.to_string_lossy().into_owned())
        .collect();
    if !defaults.is_empty() && !flag {
        m.insert("default".into(), json!(defaults));
    }
    Value::Object(m)
}

fn walk(
    cmd: &Command,
    parent: &[String],
    globals: &BTreeSet<String>,
    env: &mut BTreeSet<String>,
    out: &mut Vec<Value>,
) {
    let mut path = parent.to_vec();
    path.push(cmd.get_name().to_string());
    let subs: Vec<&Command> = cmd
        .get_subcommands()
        .filter(|s| !s.is_hide_set() && s.get_name() != "help")
        .collect();
    let args: Vec<&Arg> = cmd
        .get_arguments()
        .filter(|a| !a.is_hide_set() && !is_builtin(a) && !globals.contains(a.get_id().as_str()))
        .collect();
    for a in &args {
        if let Some(e) = a.get_env() {
            env.insert(e.to_string_lossy().into_owned());
        }
    }
    // A command runs when it has no subcommand, or its subcommand is optional
    // (`carbon cut`).
    let runs = subs.is_empty() || !cmd.is_subcommand_required_set();
    let name = path.join(" ");
    let mut c = Map::new();
    c.insert("command".into(), json!(format!("carbon {name}")));
    if runs {
        c.insert(
            "args".into(),
            Value::Array(args.iter().map(|a| arg_json(a)).collect()),
        );
        let (spec, checked) = output_of(&name).unwrap_or(("undeclared", false));
        c.insert("json".into(), json!(spec));
        c.insert("json_checked".into(), json!(checked));
    }
    if !subs.is_empty() {
        c.insert(
            "subcommands".into(),
            json!(subs.iter().map(|s| s.get_name()).collect::<Vec<_>>()),
        );
    }
    out.push(Value::Object(c));
    for s in subs {
        walk(s, &path, globals, env, out);
    }
}

/// The surface of the parser `root` (the `carbon` command).
pub fn surface(root: &Command) -> Value {
    let mut root = root.clone();
    root.build();
    let global_args: Vec<&Arg> = root
        .get_arguments()
        .filter(|a| !is_builtin(a) && a.is_global_set() && !a.is_hide_set())
        .collect();
    let globals: BTreeSet<String> = global_args.iter().map(|a| a.get_id().to_string()).collect();
    let mut env: BTreeSet<String> = global_args
        .iter()
        .filter_map(|a| a.get_env().map(|e| e.to_string_lossy().into_owned()))
        .collect();
    let mut commands = Vec::new();
    for s in root
        .get_subcommands()
        .filter(|s| !s.is_hide_set() && s.get_name() != "help")
    {
        walk(s, &[], &globals, &mut env, &mut commands);
    }
    let mut reads: BTreeMap<String, String> = env
        .into_iter()
        .map(|e| (e, "named by the parser (an option's value)".to_string()))
        .collect();
    for (k, v) in READS_ENV {
        reads.insert((*k).to_string(), (*v).to_string());
    }
    json!({
        "format": FORMAT,
        "global_args": global_args.iter().map(|a| arg_json(a)).collect::<Vec<_>>(),
        "commands": commands,
        "env": {
            "reads": reads,
            "sets": SETS_ENV.iter().map(|(k, v)| json!({"name": k, "for": v})).collect::<Vec<_>>(),
        },
        "exit_codes": EXIT_CODES.iter().map(|(c, m)| json!({"code": c, "meaning": m})).collect::<Vec<_>>(),
    })
}

/// The leaf commands (the ones that run) of a surface, by path without `carbon`.
pub fn runnable(surface: &Value) -> Vec<String> {
    surface["commands"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|c| c.get("args").is_some())
        .filter_map(|c| c["command"].as_str())
        .map(|c| c.trim_start_matches("carbon ").to_string())
        .collect()
}

// ------------------------------------------------------------------ comparing

/// One difference between two surfaces or two catalogs.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct Change {
    /// `+` added, `-` removed, `~` changed.
    pub mark: char,
    /// What changed: a command, a flag of a command, a tool, an argument.
    pub subject: String,
    /// Breaking: a client written for the older one may fail on the newer.
    pub breaking: bool,
    /// How it changed, in words.
    pub detail: String,
}

impl Change {
    pub fn new(
        mark: char,
        subject: impl Into<String>,
        breaking: bool,
        detail: impl Into<String>,
    ) -> Self {
        Change {
            mark,
            subject: subject.into(),
            breaking,
            detail: detail.into(),
        }
    }

    /// One line: `- breaking  carbon patch --overwrite: removed`.
    pub fn line(&self) -> String {
        format!(
            "{} {:<10} {}: {}",
            self.mark,
            if self.breaking {
                "breaking"
            } else {
                "compatible"
            },
            self.subject,
            self.detail
        )
    }
}

fn by<'a>(list: &'a Value, key: &str) -> BTreeMap<String, &'a Value> {
    list.as_array()
        .into_iter()
        .flatten()
        .filter_map(|v| v[key].as_str().map(|k| (k.to_string(), v)))
        .collect()
}

fn strs(v: &Value) -> BTreeSet<String> {
    v.as_array()
        .into_iter()
        .flatten()
        .filter_map(|s| s.as_str().map(str::to_owned))
        .collect()
}

fn compare_args(subject: &str, old: &Value, new: &Value, out: &mut Vec<Change>) {
    let (a, b) = (by(old, "name"), by(new, "name"));
    for (name, n) in &b {
        let s = format!("{subject} {name}");
        let Some(o) = a.get(name) else {
            let req = n["required"] == json!(true);
            out.push(Change::new(
                '+',
                s,
                req,
                if req { "added, required" } else { "added" },
            ));
            continue;
        };
        let flag = |k: &str| o[k] == json!(true);
        let now = |k: &str| n[k] == json!(true);
        if !flag("required") && now("required") {
            out.push(Change::new('~', &s, true, "now required"));
        }
        if flag("required") && !now("required") {
            out.push(Change::new('~', &s, false, "no longer required"));
        }
        if flag("takes_value") != now("takes_value") {
            out.push(Change::new(
                '~',
                &s,
                true,
                if now("takes_value") {
                    "now takes a value"
                } else {
                    "no longer takes a value"
                },
            ));
        }
        if flag("multiple") && !now("multiple") {
            out.push(Change::new('~', &s, true, "no longer repeatable"));
        }
        if !flag("multiple") && now("multiple") {
            out.push(Change::new('~', &s, false, "now repeatable"));
        }
        for (k, what) in [("short", "short form"), ("env", "environment variable")] {
            match (o.get(k), n.get(k)) {
                (Some(x), None) => out.push(Change::new(
                    '~',
                    &s,
                    true,
                    format!("{what} {} removed", x.as_str().unwrap_or("")),
                )),
                (None, Some(y)) => out.push(Change::new(
                    '~',
                    &s,
                    false,
                    format!("{what} {} added", y.as_str().unwrap_or("")),
                )),
                (Some(x), Some(y)) if x != y => out.push(Change::new(
                    '~',
                    &s,
                    true,
                    format!(
                        "{what} {} is now {}",
                        x.as_str().unwrap_or(""),
                        y.as_str().unwrap_or("")
                    ),
                )),
                _ => {}
            }
        }
        let (ov, nv) = (strs(&o["values"]), strs(&n["values"]));
        if !ov.is_empty() || !nv.is_empty() {
            let gone: Vec<&String> = ov.difference(&nv).collect();
            let added: Vec<&String> = nv.difference(&ov).collect();
            if !gone.is_empty() && !nv.is_empty() {
                out.push(Change::new(
                    '~',
                    &s,
                    true,
                    format!("values removed: {}", join(&gone)),
                ));
            }
            if !added.is_empty() && !ov.is_empty() {
                out.push(Change::new(
                    '~',
                    &s,
                    false,
                    format!("values added: {}", join(&added)),
                ));
            }
        }
        if o.get("default") != n.get("default") {
            out.push(Change::new(
                '~',
                &s,
                true,
                format!(
                    "default {} is now {}",
                    o.get("default").map_or("none".into(), Value::to_string),
                    n.get("default").map_or("none".into(), Value::to_string)
                ),
            ));
        }
    }
    for name in a.keys() {
        if !b.contains_key(name) {
            out.push(Change::new(
                '-',
                format!("{subject} {name}"),
                true,
                "removed",
            ));
        }
    }
}

fn join(v: &[&String]) -> String {
    v.iter().map(|s| s.as_str()).collect::<Vec<_>>().join(", ")
}

fn compare_output(subject: &str, old: &str, new: &str, out: &mut Vec<Change>) {
    if old == new {
        return;
    }
    let (a, b) = (shapes(old), shapes(new));
    if let (
        [
            Shape::Fields {
                required: ar,
                optional: ao,
            },
        ],
        [
            Shape::Fields {
                required: br,
                optional: bo,
            },
        ],
    ) = (a.as_slice(), b.as_slice())
    {
        let s = format!("{subject} --json");
        let a_all: BTreeSet<&String> = ar.union(ao).collect();
        let b_all: BTreeSet<&String> = br.union(bo).collect();
        for f in a_all.difference(&b_all) {
            out.push(Change::new(
                '-',
                format!("{s} .{f}"),
                true,
                "output field removed",
            ));
        }
        for f in b_all.difference(&a_all) {
            out.push(Change::new(
                '+',
                format!("{s} .{f}"),
                false,
                "output field added",
            ));
        }
        for f in ar.intersection(bo) {
            out.push(Change::new(
                '~',
                format!("{s} .{f}"),
                true,
                "output field now optional",
            ));
        }
        for f in ao.intersection(br) {
            out.push(Change::new(
                '~',
                format!("{s} .{f}"),
                false,
                "output field now always present",
            ));
        }
        return;
    }
    let breaking = a.iter().any(|x| !b.contains(x));
    out.push(Change::new(
        '~',
        format!("{subject} --json"),
        breaking,
        format!("output {old} is now {new}"),
    ));
}

/// What changed from one CLI surface to another, each change marked breaking
/// or compatible.
pub fn compare(old: &Value, new: &Value) -> Vec<Change> {
    let mut out = Vec::new();
    compare_args("carbon", &old["global_args"], &new["global_args"], &mut out);
    let (a, b) = (
        by(&old["commands"], "command"),
        by(&new["commands"], "command"),
    );
    for (name, n) in &b {
        let Some(o) = a.get(name) else {
            out.push(Change::new('+', name.clone(), false, "command added"));
            continue;
        };
        match (o.get("args"), n.get("args")) {
            (Some(x), Some(y)) => {
                compare_args(name, x, y, &mut out);
                compare_output(
                    name,
                    o["json"].as_str().unwrap_or(""),
                    n["json"].as_str().unwrap_or(""),
                    &mut out,
                );
            }
            (Some(_), None) => out.push(Change::new(
                '~',
                name.clone(),
                true,
                "no longer runs without a subcommand",
            )),
            (None, Some(_)) => out.push(Change::new(
                '~',
                name.clone(),
                false,
                "now runs without a subcommand",
            )),
            (None, None) => {}
        }
    }
    for name in a.keys() {
        if !b.contains_key(name) {
            out.push(Change::new('-', name.clone(), true, "command removed"));
        }
    }
    let env = |v: &Value| -> BTreeSet<String> {
        v["env"]["reads"]
            .as_object()
            .map(|m| m.keys().cloned().collect())
            .unwrap_or_default()
    };
    let (ea, eb) = (env(old), env(new));
    for e in eb.difference(&ea) {
        out.push(Change::new(
            '+',
            format!("${e}"),
            false,
            "environment variable read",
        ));
    }
    for e in ea.difference(&eb) {
        out.push(Change::new(
            '-',
            format!("${e}"),
            true,
            "environment variable no longer read",
        ));
    }
    let codes = |v: &Value| -> BTreeMap<String, String> {
        v["exit_codes"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|c| {
                (
                    c["code"].to_string(),
                    c["meaning"].as_str().unwrap_or("").to_string(),
                )
            })
            .collect()
    };
    let (ca, cb) = (codes(old), codes(new));
    for (c, m) in &cb {
        match ca.get(c) {
            None => out.push(Change::new('+', format!("exit {c}"), false, m.clone())),
            Some(prev) if prev != m => out.push(Change::new(
                '~',
                format!("exit {c}"),
                false,
                format!("now: {m}"),
            )),
            _ => {}
        }
    }
    for c in ca.keys() {
        if !cb.contains_key(c) {
            out.push(Change::new(
                '-',
                format!("exit {c}"),
                true,
                "exit code removed",
            ));
        }
    }
    out
}

/// The path (without `carbon`) of the command a command line runs, by the
/// parser `root`; None when it does not parse.
pub fn command_path(root: &Command, args: &[String]) -> Option<String> {
    let m = root
        .clone()
        .try_get_matches_from(std::iter::once("carbon".to_string()).chain(args.iter().cloned()))
        .ok()?;
    let mut path = Vec::new();
    let mut cur = &m;
    while let Some((name, sub)) = cur.subcommand() {
        path.push(name.to_string());
        cur = sub;
    }
    Some(path.join(" "))
}
