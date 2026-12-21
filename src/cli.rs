//! The command line: clap definitions and dispatch. Every command that reaches
//! the server goes through a [`Session`], which puts `workspace` on every call.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::io::{Read as _, Write as _};
use std::path::PathBuf;
use std::process::ExitCode;

use anyhow::{Context, Result, anyhow, bail};
use base64::Engine as _;
use clap::parser::ValueSource;
use clap::{ArgMatches, Args, CommandFactory, FromArgMatches, Parser, Subcommand};
use serde_json::{Map, Value, json};

use crate::auth::{self, TokenSource};
use crate::catalog;
use crate::config::{self, Config, Settings};
use crate::deploy::{self, Phase};
use crate::marker;
use crate::materialize::{self, MaterializeError, Selector};
use crate::mcp::{self, ClientOptions, McpClient, McpError};
use crate::output::{self, emit, field};
use crate::patch::{self, Content};
use crate::review;
use crate::session::Session;
use crate::verify;

/// `carbon --version`: the client's own version and the Carbon MCP API
/// version it speaks (two separate versions).
pub const VERSION_LINE: &str = concat!(
    env!("CARGO_PKG_VERSION"),
    " (Carbon MCP API ",
    crate::mcp_api_version!(),
    ")"
);

pub const EXIT_ERROR: u8 = 1;
pub const EXIT_USAGE: u8 = 2;
/// A verification failed: a digest, a manifest, a seal or a signature.
pub const EXIT_VERIFY: u8 = 3;

const ABOUT: &str = "The Carbon SCM command-line client. The commit is a call; the record is the store; Git is a phenotype.";
const LONG_ABOUT: &str = "The Carbon SCM command-line client.\n\nEvery command is one call, or a short fixed sequence of calls, against a Carbon SCM server (Carbon Forge, or any server that implements the specification). There is no clone, checkout, status, commit, pull or push of a local tree: reads go to the record, writes are explicit operations with an intent on a lane, and `materialize` writes a verified, disposable build input that no command ever reads back.";

#[derive(Debug, Parser)]
#[command(name = "carbon", version = VERSION_LINE, about = ABOUT, long_about = LONG_ABOUT, propagate_version = true)]
pub struct Cli {
    /// MCP endpoint of the Carbon SCM server [default: https://carbonforge.dev/api/mcp].
    /// A bare host (`acme.carbonforge.dev`) means `https://<host>/api/mcp`.
    /// `carbon version --server` (no value) checks the configured server.
    #[arg(long, global = true, env = "CARBON_SERVER", value_name = "URL", num_args = 0..=1, default_missing_value = "")]
    pub server: Option<String>,
    /// Workspace (UUID or slug) every call acts in.
    #[arg(
        long,
        short = 'w',
        global = true,
        env = "CARBON_WORKSPACE",
        value_name = "UUID|SLUG"
    )]
    pub workspace: Option<String>,
    /// Instance (slug or UUID) to resolve a workspace slug within (apex tokens).
    #[arg(long, global = true, env = "CARBON_INSTANCE", value_name = "SLUG|UUID")]
    pub instance: Option<String>,
    /// The code tree (path or UUID) for tree, materialize, patch and archive commands.
    #[arg(
        long,
        short = 't',
        global = true,
        env = "CARBON_TREE",
        value_name = "PATH|UUID"
    )]
    pub tree: Option<String>,
    /// The profile: its own server, workspace, instance and sign-in (`carbon
    /// config profiles`). Without it, CARBON_PROFILE, then the config's active
    /// profile, then the default profile.
    #[arg(long, global = true, env = "CARBON_PROFILE", value_name = "NAME", value_parser = parse_profile)]
    pub profile: Option<String>,
    /// With a grant-backed profile: act in a session of its own on the seat,
    /// labelled `<profile>/<name>`, so agents sharing the profile are told
    /// apart; each holds its own token. Without it, the profile's own session.
    #[arg(long, global = true, env = "CARBON_SESSION", value_name = "NAME", value_parser = parse_session)]
    pub session: Option<String>,
    /// Read the token from the first line of stdin.
    #[arg(long, global = true)]
    pub token_stdin: bool,
    /// Print JSON.
    #[arg(long, global = true)]
    pub json: bool,
    /// Print each request and response to stderr, credentials redacted.
    #[arg(long, global = true)]
    pub debug: bool,
    /// Proceed even when the server speaks another major Carbon MCP API version.
    #[arg(long, global = true)]
    pub ignore_version: bool,
    #[command(subcommand)]
    pub command: Command,
}

#[derive(Debug, Subcommand)]
pub enum Command {
    /// Store, remove or inspect the token for a server.
    Auth {
        #[command(subcommand)]
        cmd: AuthCmd,
    },
    /// Show or change the profiles and their settings: server, workspace, instance.
    Config {
        #[command(subcommand)]
        cmd: ConfigCmd,
    },
    /// Print this client's version; with --server, the server's too.
    Version,
    /// Install another carbon release for this platform from GitHub Releases,
    /// in place of this one: with no --to, the newest release whose Carbon MCP
    /// API has the server's MAJOR (from carbon-scm.com/cli/releases.json). The
    /// asset must match the release's SHA256SUMS; releases are checksummed,
    /// not signed. The binary is replaced atomically.
    Upgrade(UpgradeArgs),
    /// Orientation for the workspace (cortex.ground).
    Ground,
    /// List the tools the server offers (tools/list).
    Tools,
    /// The Carbon MCP API catalog as canonical JSON: capture it, check a file
    /// offline, or compare a file with the server (ADR-0004 D6). The API is
    /// the SCM tools a server marks in tools/list (ADR-0009).
    Api {
        #[command(subcommand)]
        cmd: ApiCmd,
    },
    /// Read a code tree; fork it or sync a fork; archive it or move it to the trash.
    Tree {
        #[command(subcommand)]
        cmd: TreeCmd,
    },
    /// Write a verified, disposable build input from a code tree.
    Materialize(MaterializeArgs),
    /// Read a blob.
    Blob {
        #[command(subcommand)]
        cmd: BlobCmd,
    },
    /// Change a code tree on a lane: explicit operations with an intent.
    Patch(PatchArgs),
    /// Lanes: list, create, get, diff, conflicts, approve, land, abandon.
    Lane {
        #[command(subcommand)]
        cmd: LaneCmd,
    },
    /// Clearance: ask for review to land a lane, here or, from a fork, on
    /// its upstream.
    Clearance {
        #[command(subcommand)]
        cmd: ClearanceCmd,
    },
    /// Cut a sealed snapshot of the workspace (snapshots.cut), prepare and
    /// approve a gated cut's candidate, or read cut notes.
    Cut(CutArgs),
    /// The git archive, Carbon's phenotype: render, push, publish, verify, deploy status.
    Archive {
        #[command(subcommand)]
        cmd: ArchiveCmd,
    },
    /// Offline verification of digests, trailers and seals.
    Seal {
        #[command(subcommand)]
        cmd: SealCmd,
    },
    /// Carbon Forge ledgers: bulk import of JSON Lines, archive and the
    /// trash. Ledgers are Carbon Forge's own object, not part of the Carbon
    /// MCP API; a server without them refuses the call.
    Ledger {
        #[command(subcommand)]
        cmd: LedgerCmd,
    },
    /// Carbon Forge grounding documents: change part of one in place.
    /// Grounding is Carbon Forge's own object, not part of the Carbon MCP
    /// API; a server without it refuses the call.
    Grounding {
        #[command(subcommand)]
        cmd: GroundingCmd,
    },
    /// Carbon Forge imports: a git repository into this workspace. Imports
    /// are Carbon Forge's own tools, not part of the Carbon MCP API; a server
    /// without them refuses the call.
    Import {
        #[command(subcommand)]
        cmd: ImportCmd,
    },
    /// Carbon Forge seat grants: ask for one from the command line, without
    /// opening Settings › Agent grants. Seat grants and proposals are Carbon
    /// Forge's own tools, not part of the Carbon MCP API; a server without
    /// them refuses the call.
    Grant {
        #[command(subcommand)]
        cmd: GrantCmd,
    },
    /// Carbon Forge decisions: link one to another, or remove the link
    /// (Carbon Forge ADR-0240 D1). Decisions are Carbon Forge's own object,
    /// not part of the Carbon MCP API; a server without them refuses the call.
    Decision {
        #[command(subcommand)]
        cmd: DecisionCmd,
    },
    /// Read the workspace's seats (Carbon SCM 8.2.2, R13.25, R13.26): list
    /// the live ones, or with --include-retired every one, or only the seats
    /// under one seat; read one by key, label or id, retired or not.
    Seats {
        #[command(subcommand)]
        cmd: SeatsCmd,
    },
    /// Call any tool the server offers: `carbon call <tool> '<json arguments>'`.
    Call(CallArgs),
    /// Run a command with this server's token, server and workspace in its
    /// environment (CARBON_TOKEN, CARBON_SERVER, CARBON_PROFILE,
    /// CARBON_WORKSPACE, CARBON_INSTANCE, CARBON_TREE). The token reaches only the child; carbon
    /// never prints it. `carbon <name>` runs the extension `carbon-<name>` the same way.
    Exec(ExecArgs),
    /// Spawn a child of this session and run a harness as it (Carbon Forge
    /// ADR-0234 D4.1): under a profile backed by a seat grant that allows
    /// spawning, propose a child seat (`tokens.spawn`), wait until a person
    /// accepts it (Carbon SCM R8.15b), mint a narrowed child token on it,
    /// write the child's CLI profile and MCP client config into a private
    /// directory of its own, run the command with them, and ask for the
    /// child's end (`tokens.end_spawn`), which suspends it at once and
    /// proposes its retirement to a person (R8.17a), and remove the directory
    /// when it exits. A rejected child seat runs nothing. While the command runs, carbon is the child's token broker: it
    /// renews the child's token before it expires and answers it on a Unix
    /// socket in that directory, so the token is in no environment and no
    /// file, and carbon never prints it. Not isolated: the child runs as this
    /// user, where this user's credentials can be read.
    Spawn(SpawnArgs),
    /// MCP for a spawned child's harness.
    Mcp {
        #[command(subcommand)]
        cmd: McpCmd,
    },
    /// Compare two carbon releases: their CLI surfaces (commands, flags,
    /// environment variables, exit codes, `--json` output shapes, from each
    /// release's cli-surface.json), the Carbon MCP API versions they speak,
    /// and the notes of every release in between, from carbon-scm.com. Each
    /// change is marked breaking or compatible; exit 3 on any breaking change.
    /// A release from before cli-surface.json existed has its surface "not
    /// recorded".
    Changes(ChangesArgs),
    /// Print this command-line reference as Markdown (docs/reference.md), or
    /// with --surface the CLI surface as JSON (cli-surface.json).
    #[command(hide = true)]
    Reference {
        /// Print cli-surface.json instead.
        #[arg(long)]
        surface: bool,
    },
    /// Any other command runs the extension `carbon-<name>` found on PATH,
    /// with the environment of `carbon exec` (ADR-0009 D6).
    #[command(external_subcommand)]
    External(Vec<OsString>),
}

#[derive(Debug, Subcommand)]
pub enum LedgerCmd {
    /// Import a JSON Lines file into a ledger, in file order (ledgers.import).
    /// Each line is one entry: kind, body_md, and optionally title, metadata,
    /// tags and refs, plus source_ref (required: the line's idempotency key,
    /// so a rerun skips what is already in), source_created_at and
    /// source_author. A `ledgers.export` JSON Lines file is in this format.
    /// The file is read and sent in batches; the first bad line stops the
    /// import and is named by its line number in the file. Needs ledger admin.
    Import(LedgerImportArgs),
    /// Archive a ledger (ledgers.archive): read-only, out of the ledger list,
    /// search and the graph, every entry still readable. Never purged. Needs
    /// editor.
    Archive(LifecycleNoteArgs),
    /// Make an archived ledger writable again (ledgers.unarchive). Needs editor.
    Unarchive(LifecycleNoteArgs),
    /// Move a ledger to the trash with its entries (ledgers.soft_delete);
    /// `restore` brings it back until the workspace's retention window ends.
    /// Refused while it is archived. Needs editor.
    Delete(LedgerOneArgs),
    /// Restore a ledger from the trash, by the path or UUID it had
    /// (ledgers.restore). Needs editor.
    Restore(LedgerOneArgs),
}

#[derive(Debug, Subcommand)]
pub enum DecisionCmd {
    /// Link a decision, or one of its clauses, to another decision or clause
    /// (decisions.link): supersedes, amends (name the target's clauses with
    /// --clauses), depends_on, builds_on, conflicts_with or related (with a
    /// --note). The target may be in another workspace or instance; one you
    /// cannot read is linked by reference and reads "no permission", valid
    /// or not. The target reads the inverse. Needs editor.
    Link(DecisionLinkArgs),
    /// Remove a decision's link to another decision, by the link's id as
    /// the decision shows it (decisions.unlink). Needs editor.
    Unlink(DecisionUnlinkArgs),
}

#[derive(Debug, Subcommand)]
pub enum SeatsCmd {
    /// List seats (seats.list): one line a seat, with its key, label, state,
    /// parent and live sessions out of its cap, then the caps. Live seats
    /// only unless --include-retired.
    List(SeatsListArgs),
    /// Read one seat by key, label or id, retired or not (seats.get).
    Get(SeatsGetArgs),
}

#[derive(Debug, Args)]
pub struct SeatsListArgs {
    /// Also list retired seats and ended child seats.
    #[arg(long)]
    pub include_retired: bool,
    /// Only the seats directly under the seat this profile's session holds.
    #[arg(long, conflicts_with = "parent")]
    pub children: bool,
    /// Only the seats directly under this seat: its key, label or id.
    #[arg(long, value_name = "SEAT")]
    pub parent: Option<String>,
}

#[derive(Debug, Args)]
pub struct SeatsGetArgs {
    /// The seat: its key (SEAT-4), label or id.
    pub seat: String,
}

#[derive(Debug, Args)]
pub struct DecisionLinkArgs {
    /// The decision the link is from: its key (DEC-12), number or UUID.
    pub decision: String,
    /// supersedes, amends, depends_on, builds_on, conflicts_with or related.
    #[arg(value_parser = ["supersedes", "amends", "depends_on", "builds_on", "conflicts_with", "related"])]
    pub kind: String,
    /// The decision linked: its key, number or UUID.
    pub target: String,
    /// The link is from this clause of the decision.
    #[arg(long)]
    pub clause: Option<u32>,
    /// One clause of the target (not for amends or supersedes).
    #[arg(long)]
    pub target_clause: Option<u32>,
    /// amends: the target's clauses it changes, comma-separated (2,3).
    #[arg(long, value_delimiter = ',')]
    pub clauses: Vec<u32>,
    /// The target's workspace (slug or UUID), when it is not this one.
    #[arg(long)]
    pub target_workspace: Option<String>,
    /// The target workspace's instance (slug or UUID); needs --target-workspace.
    #[arg(long, requires = "target_workspace")]
    pub target_instance: Option<String>,
    /// Why, kept on the event. Required for related.
    #[arg(long)]
    pub note: Option<String>,
}

#[derive(Debug, Args)]
pub struct DecisionUnlinkArgs {
    /// The decision the link is from.
    pub decision: String,
    /// The link's id, as the decision's `decision_links.out` shows it.
    pub link_id: String,
    /// Why, kept on the event.
    #[arg(long)]
    pub note: Option<String>,
}

#[derive(Debug, Subcommand)]
pub enum GroundingCmd {
    /// Change part of a grounding document by find and replace
    /// (workspaces.update_grounding, or cortex.update_grounding with
    /// --instance-document). The edits are applied in order to the stored
    /// text, so the document never passes through the caller. Each edit's
    /// old text must match exactly once unless it replaces all; if any edit
    /// is missing or ambiguous, nothing is written and the error names it.
    /// Give one edit with --old and --new, or several with --edits. The
    /// workspace is named by UUID. Needs workspace admin, or instance admin
    /// for the instance's document.
    Patch(GroundingPatchArgs),
}

#[derive(Debug, Args)]
pub struct GroundingPatchArgs {
    /// Patch the instance's grounding document, not the workspace's.
    #[arg(long = "instance-document")]
    pub instance_document: bool,
    /// The text to find in the stored document, byte for byte.
    #[arg(long, value_name = "TEXT")]
    pub old: Option<String>,
    /// The text that replaces it; may be empty.
    #[arg(long, value_name = "TEXT")]
    pub new: Option<String>,
    /// Replace every occurrence of --old, not exactly one.
    #[arg(long)]
    pub replace_all: bool,
    /// A JSON file holding a list of edits, each `{"old_string", "new_string",
    /// "replace_all"?}`, applied in order; `-` for stdin.
    #[arg(long, value_name = "FILE")]
    pub edits: Option<PathBuf>,
    /// The document's updatedAt as you read it (`carbon ground --json`): the
    /// write is refused if the document was written since.
    #[arg(long, value_name = "TIME")]
    pub expected_updated_at: Option<String>,
    /// Answer the size and the replacement counts the write would leave;
    /// write nothing.
    #[arg(long)]
    pub dry_run: bool,
}

#[derive(Debug, Args)]
pub struct LedgerOneArgs {
    /// The ledger, by path or UUID.
    pub ledger: String,
}

#[derive(Debug, Args)]
pub struct LifecycleNoteArgs {
    /// The ledger, by path or UUID.
    pub ledger: String,
    /// Why, kept with the audit record.
    #[arg(long)]
    pub note: Option<String>,
}

/// A code tree's archive and trash (Carbon Forge's own tools, not the
/// Carbon MCP API).
#[derive(Debug, Args)]
pub struct TreeLifecycleArgs {
    /// The tree (path or UUID); defaults to --tree.
    pub tree: Option<String>,
}

#[derive(Debug, Args)]
pub struct TreeArchiveArgs {
    /// The tree (path or UUID); defaults to --tree.
    pub tree: Option<String>,
    /// Why, kept with the audit record.
    #[arg(long)]
    pub note: Option<String>,
}

#[derive(Debug, Subcommand)]
pub enum GrantCmd {
    /// Ask for a seat grant (Carbon Forge ADR-0230 D4; carbon-scm DEC-11):
    /// propose `seat_grant.create` for the seat with the credential of the
    /// --via profile, wait for its owner to accept it under Waiting for you,
    /// then make the grant-backed profile named by --profile (the seat's
    /// label when not given). The new profile holds no credential and
    /// nothing secret is printed: it exchanges the via profile's credential
    /// under the grant on use. A rejected or withdrawn proposal makes no
    /// profile; one still waiting when --wait runs out is resumed with
    /// --proposal.
    Request(GrantRequestArgs),
}

#[derive(Debug, Args)]
pub struct GrantRequestArgs {
    /// The seat to be granted, by label, key or id.
    #[arg(long, value_name = "LABEL")]
    pub seat: String,
    /// The signed-in profile that proposes, and whose credential the new
    /// profile exchanges with; `default` when not given.
    #[arg(long, value_name = "NAME", value_parser = parse_profile)]
    pub via: Option<String>,
    /// The tool preset the grant's tokens get; the person may change it
    /// before accepting.
    #[arg(long, value_name = "PRESET", default_value = "record_writer")]
    pub tools: String,
    /// The workspaces the grant reaches, by UUID; repeat for more. Without
    /// it the grant follows the seat's scope: every workspace of the
    /// instance for an instance-scoped seat, the seat's own otherwise.
    #[arg(long = "reach", value_name = "UUID")]
    pub reach: Vec<String>,
    /// Ask for a read-only grant.
    #[arg(long)]
    pub read_only: bool,
    /// Days until the grant expires (1 to 30; the server's default is 7).
    #[arg(long, value_name = "DAYS", value_parser = clap::value_parser!(u32).range(1..=30))]
    pub days: Option<u32>,
    /// Where the request comes from, as the person who decides reads it.
    #[arg(long, value_name = "TEXT")]
    pub source: Option<String>,
    /// Wait on a proposal already made (its key, PROP-n) instead of making one.
    #[arg(long, value_name = "KEY")]
    pub proposal: Option<String>,
    /// Seconds to wait for the decision before giving up (the proposal
    /// keeps waiting; resume with --proposal).
    #[arg(long, value_name = "SECONDS", default_value_t = 900)]
    pub wait: u64,
    /// Seconds between reads of the proposal.
    #[arg(long, value_name = "SECONDS", default_value_t = 5, value_parser = clap::value_parser!(u64).range(1..))]
    pub interval: u64,
}

#[derive(Debug, Subcommand)]
pub enum ImportCmd {
    /// Import a git repository from any public endpoint (imports.start_git):
    /// https://, ssh:// or user@host:path, or git://. Without --into, its
    /// files land as pages, media and library files; with --into, as one
    /// code tree at that path, onto the trunk. Waits for the import and
    /// prints its report; exit 1 when it failed. Needs editor. For a private
    /// repository, a wiki or a docs site, call imports.start_git with
    /// `carbon call`.
    Git(ImportGitArgs),
}

#[derive(Debug, Args)]
pub struct ImportGitArgs {
    /// The repository's url.
    pub url: String,
    /// A branch or tag; the default branch when omitted.
    #[arg(long = "ref", value_name = "REF")]
    pub git_ref: Option<String>,
    /// Land the repository as one code tree at this path.
    #[arg(long, value_name = "TREE PATH")]
    pub into: Option<String>,
    /// Replay the ref's first-parent history, one changeset per commit, each
    /// carrying its commit's message and the original commit id. Without it
    /// the tree is the tip alone.
    #[arg(long, requires = "into")]
    pub history: bool,
    /// A branch to bring in as a lane beside the history (repeatable).
    #[arg(long = "branch", value_name = "BRANCH", requires = "history")]
    pub branches: Vec<String>,
    /// Take a cut named after the newest tag at the end, when it names the tip.
    #[arg(long, requires = "history")]
    pub cut_from_tag: bool,
    /// Print the import's id and return without waiting for it.
    #[arg(long)]
    pub no_wait: bool,
}

#[derive(Debug, Args)]
pub struct LedgerImportArgs {
    /// The ledger, by path or UUID.
    pub ledger: String,
    /// The JSON Lines file, or `-` for stdin.
    pub file: PathBuf,
    /// Validate every line and report what would be imported; write nothing.
    #[arg(long)]
    pub dry_run: bool,
    /// Lines sent per call (1 to 50000). Each call is one request the
    /// server must finish within a deploy's drain, so the default keeps it
    /// to about two minutes on a loaded server.
    #[arg(long, default_value_t = 1000, value_parser = clap::value_parser!(u32).range(1..=50000))]
    pub batch: u32,
}

#[derive(Debug, Subcommand)]
pub enum ApiCmd {
    /// Capture the server's Carbon MCP API (initialize, then the tools
    /// tools/list marks with `_meta["carbon-scm.com/api"]`) as canonical JSON
    /// with its catalog_sha256. The server's other tools, resources and prompts
    /// are its own and are left out. tools/list answers what the token may see:
    /// capture with a token that holds every SCM tool.
    Catalog {
        /// Write the catalog to this file instead of stdout.
        #[arg(long, short = 'o', value_name = "FILE")]
        out: Option<PathBuf>,
    },
    /// Check a catalog file offline: its format, its canonical form, its
    /// catalog_sha256, that it holds exactly the SCM tools, and that its
    /// api_version is this carbon's. Exit 3 when any check fails.
    Verify {
        /// The catalog file.
        file: PathBuf,
    },
    /// Compare a catalog file with the server's Carbon MCP API now: tools
    /// added, removed or changed; exit 3 when they differ. Or, with --from,
    /// compare two Carbon MCP API versions as carbon-scm.com serves them
    /// (`/api/carbon-mcp-api-X.Y.Z.json`), or one with the server: `+`
    /// added, `-` removed, `~` changed, per tool and argument, each marked
    /// breaking or compatible by ADR-0004 D2; exit 3 on any breaking change.
    Diff {
        /// The catalog file.
        #[arg(required_unless_present = "from", conflicts_with_all = ["from", "to"])]
        file: Option<PathBuf>,
        /// The older Carbon MCP API version (`X.Y.Z`).
        #[arg(long, value_name = "API-VERSION")]
        from: Option<String>,
        /// The newer Carbon MCP API version, or `server` for the server's
        /// API now [default: server].
        #[arg(long, value_name = "API-VERSION|server", requires = "from")]
        to: Option<String>,
    },
}

#[derive(Debug, Args)]
pub struct ChangesArgs {
    /// The older carbon release (`X.Y.Z`).
    #[arg(long, value_name = "CLI-VERSION")]
    pub from: String,
    /// The newer carbon release, or `latest` [default: latest].
    #[arg(long, value_name = "CLI-VERSION|latest", default_value = "latest")]
    pub to: String,
}

#[derive(Debug, Args)]
pub struct UpgradeArgs {
    /// The release to install (`X.Y.Z`). Without it, the newest release that
    /// speaks the server's Carbon MCP API MAJOR.
    #[arg(long, value_name = "VERSION")]
    pub to: Option<String>,
    /// Replace this file instead of the running carbon.
    #[arg(long, value_name = "FILE")]
    pub path: Option<PathBuf>,
}

#[derive(Debug, Args)]
pub struct ExecArgs {
    /// The command and its arguments, after `--`.
    #[arg(
        trailing_var_arg = true,
        allow_hyphen_values = true,
        required = true,
        value_name = "COMMAND"
    )]
    pub command: Vec<String>,
}

#[derive(Debug, Subcommand)]
pub enum McpCmd {
    /// An MCP server on stdio that forwards to this server's Carbon MCP
    /// endpoint with the token a spawned child's broker holds, asked for on
    /// each request, so the harness never holds the secret (Carbon Forge
    /// ADR-0234 D6). Runs under a child's profile; the `.mcp.json` that
    /// `carbon spawn` writes runs it.
    Proxy,
}

#[derive(Debug, Args)]
pub struct SpawnArgs {
    /// The child seat's label, unique among the workspace's live seats; also
    /// the name of the child's CLI profile (1 to 32 lowercase letters, digits
    /// and dashes).
    #[arg(long, value_name = "LABEL", value_parser = parse_profile)]
    pub seat: String,
    /// A workspace the child reaches (UUID), optionally held to one tree path
    /// and one lane there: `<uuid>` or `<uuid>:<tree_path>:<lane>`. Repeat
    /// for each; default: every workspace this session's token reaches.
    #[arg(long = "reach", value_name = "UUID[:TREE_PATH:LANE]")]
    pub reach: Vec<String>,
    /// The child's tools, comma-separated or repeated; each one this
    /// session's token holds. Default: this token's, but none that mints,
    /// exchanges or spawns.
    #[arg(long, value_name = "TOOL", value_delimiter = ',')]
    pub tools: Vec<String>,
    /// The child's role cap: `viewer`, or this token's own (the default).
    #[arg(long, value_name = "inherit|viewer")]
    pub role_cap: Option<String>,
    /// Seconds the child's token lives; default and most: this session's
    /// token's remaining life.
    #[arg(long, value_name = "SECONDS")]
    pub lifetime: Option<u64>,
    /// The harness the child runs, recorded on its session (default: the
    /// command's file name).
    #[arg(long, value_name = "NAME")]
    pub harness: Option<String>,
    /// The model the child runs, recorded on its session.
    #[arg(long, value_name = "NAME")]
    pub model: Option<String>,
    /// What the child is spawned to do, set as its seat's brief in the same
    /// act (Carbon SCM R8.15a): a record by key (`ITEM-12`) or id, or a page
    /// by path, with `#<heading>` for one section of it, in the child seat's
    /// own workspace unless `--brief-workspace` names another. Renewals keep
    /// it.
    #[arg(long, value_name = "KEY|ID|PATH[#HEADING]")]
    pub brief: Option<String>,
    /// The workspace the brief is in, by slug or UUID, when it is not the
    /// child seat's own.
    #[arg(long, value_name = "WORKSPACE", requires = "brief")]
    pub brief_workspace: Option<String>,
    /// A child seat an agent makes waits on a person's acceptance (Carbon
    /// SCM R8.15b): resume waiting on the proposal the first run named.
    #[arg(long, value_name = "PROP-N")]
    pub proposal: Option<String>,
    /// Seconds to wait for the child seat's acceptance before giving up (the
    /// proposal keeps waiting; resume with --proposal).
    #[arg(long, value_name = "SECONDS", default_value_t = 900)]
    pub wait: u64,
    /// Seconds between two asks while the child seat waits.
    #[arg(long, value_name = "SECONDS", default_value_t = 5, value_parser = clap::value_parser!(u64).range(1..))]
    pub interval: u64,
    /// The harness command and its arguments, after `--`. Only after it: a
    /// mistyped flag before `--` is a usage error, never the command, so it
    /// spawns no child.
    #[arg(
        last = true,
        allow_hyphen_values = true,
        required = true,
        value_name = "COMMAND"
    )]
    pub command: Vec<String>,
}

#[derive(Debug, Subcommand)]
pub enum AuthCmd {
    /// Sign in through the browser (OAuth), or store a pasted API token with
    /// --with-token. With stdin not a terminal, reads a token from stdin.
    Login {
        /// Paste an API token instead of signing in through the browser.
        #[arg(long)]
        with_token: bool,
        /// Print the sign-in URL instead of opening a browser.
        #[arg(long, conflicts_with = "with_token")]
        no_browser: bool,
        /// What this sign-in is for, suggested on the consent page and shown
        /// in OAuth connections (default: "carbon CLI on <host>, <date>").
        #[arg(long, value_name = "TEXT", conflicts_with = "with_token")]
        note: Option<String>,
        /// Store the credential without checking it against the server.
        #[arg(long)]
        no_verify: bool,
    },
    /// Remove the server's token or sign-in from the OS keychain (revoking a sign-in).
    Logout,
    /// Where the token comes from (never the token itself).
    Status {
        /// Also connect, and show the server's Carbon MCP API version.
        #[arg(long)]
        check: bool,
    },
    /// Every profile, its server and workspace, and how it is signed in, read
    /// from the OS keychain alone: no server is called and no token is shown.
    List,
    /// Move this profile's sign-in, and the token it holds under a seat
    /// grant, between the OS keychain and the file store, and set its
    /// token_store. Each is written, read back and checked by fingerprint
    /// before it leaves the old store; only fingerprints are printed.
    Migrate {
        /// Where the tokens go: file or keychain.
        #[arg(long, value_parser = ["file", "keychain"])]
        to: String,
    },
}

#[derive(Debug, Subcommand)]
pub enum ConfigCmd {
    /// Print the chosen profile's settings.
    Show,
    /// Print the config file's path.
    Path,
    /// Set the chosen profile's server, workspace, instance, grant, via or token_store.
    Set {
        /// server, workspace, instance, grant, via or token_store (keychain or file).
        key: String,
        /// The value; for server, a URL or a bare host.
        value: String,
    },
    /// Clear the chosen profile's server, workspace, instance, grant, via or token_store.
    Unset {
        /// server, workspace, instance, grant, via or token_store.
        key: String,
    },
    /// List, create, activate or delete profiles.
    Profiles {
        #[command(subcommand)]
        cmd: ProfilesCmd,
    },
}

#[derive(Debug, Subcommand)]
pub enum ProfilesCmd {
    /// Every profile and its settings, the active one marked.
    List,
    /// Make a profile, with the --server, --workspace and --instance given on
    /// the command line (never those from the environment). With --grant it
    /// is grant-backed: it holds no credential, and acts with tokens
    /// exchanged under that seat grant with its via profile's credential.
    Create {
        /// The profile's name: 1 to 32 lowercase letters, digits and dashes.
        #[arg(value_parser = parse_profile)]
        name: String,
        /// Also make it the active profile.
        #[arg(long)]
        activate: bool,
        /// The seat grant (its UUID, from Settings › Agent grants) the profile
        /// acts under.
        #[arg(long, value_name = "GRANT", value_parser = parse_grant)]
        grant: Option<String>,
        /// The profile whose credential exchanges under the grant; `default`
        /// when not given.
        #[arg(long, value_name = "NAME", requires = "grant", value_parser = parse_profile)]
        via: Option<String>,
    },
    /// Make a profile the one used without --profile or CARBON_PROFILE.
    Activate {
        /// The profile's name; `default` for the default profile.
        #[arg(value_parser = parse_profile)]
        name: String,
    },
    /// Sign a profile out as `auth logout` does, and remove it.
    Delete {
        /// The profile's name.
        #[arg(value_parser = parse_profile)]
        name: String,
    },
}

/// Which state of a tree: the trunk by default.
#[derive(Debug, Clone, Default, Args)]
#[group(id = "at", multiple = false)]
pub struct At {
    /// Through this lane (trunk with the lane's patches, composed now).
    #[arg(long)]
    pub lane: Option<String>,
    /// This revision of the tree.
    #[arg(long)]
    pub revision: Option<u64>,
    /// The revision this cut's snapshot holds.
    #[arg(long)]
    pub cut: Option<String>,
    /// The revision this snapshot holds.
    #[arg(long)]
    pub snapshot: Option<String>,
}

#[derive(Debug, Subcommand)]
pub enum TreeCmd {
    /// A tree's revision, metadata and entries (trees.get).
    Get(TreeGetArgs),
    /// Search a tree's text files (trees.grep).
    Grep(TreeGrepArgs),
    /// Same as `carbon materialize`.
    Materialize(MaterializeArgs),
    /// Archive a tree (trees.archive): read-only, out of the code index,
    /// files.list and perspectives, still read by path and captured by every
    /// cut. Never purged. Refused while an open lane changes it. A Carbon
    /// Forge tool, not part of the Carbon MCP API. Needs editor.
    Archive(TreeArchiveArgs),
    /// Make an archived tree writable again (trees.unarchive). Needs editor.
    Unarchive(TreeArchiveArgs),
    /// Move a tree to the trash (trees.soft_delete); `restore` brings it back
    /// until the workspace's retention window ends, and a tree a cut names is
    /// never purged. Refused while it is archived, while an open lane changes
    /// it, or while it has an archive remote. Needs editor.
    Delete(TreeLifecycleArgs),
    /// Restore a tree from the trash, by the path or UUID it had
    /// (trees.restore). Needs editor.
    Restore(TreeLifecycleArgs),
    /// Make a tree in this workspace from a tree you read, its upstream, at
    /// its current revision or a cut (trees.fork). The fork has its own
    /// trunk, lanes and cuts and never writes to its upstream. Needs editor.
    Fork(TreeForkArgs),
    /// Bring a cut of a fork's upstream into the fork as a new lane
    /// (trees.sync_from_upstream): its patch meets the fork's own changes as
    /// conflicts, and landing it moves the sync point. Needs editor.
    Sync(TreeSyncArgs),
}

#[derive(Debug, Args)]
pub struct TreeForkArgs {
    /// The upstream tree (path or UUID in its workspace).
    pub upstream: String,
    /// The upstream's workspace (UUID or slug), on the same instance;
    /// defaults to the workspace the call acts in.
    #[arg(long, value_name = "UUID|SLUG")]
    pub upstream_workspace: Option<String>,
    /// Fork at this cut of the upstream's workspace; default its current revision.
    #[arg(long)]
    pub cut: Option<String>,
    /// The fork's path in this workspace; default the upstream's path.
    #[arg(long, value_name = "TREE PATH")]
    pub into: Option<String>,
    /// The intent of the fork's first changeset.
    #[arg(long)]
    pub intent: Option<String>,
    /// Retry key: a repeat with the same arguments answers the first result.
    #[arg(long)]
    pub idempotency_key: Option<String>,
}

#[derive(Debug, Args)]
pub struct TreeSyncArgs {
    /// The fork (path or UUID); defaults to --tree.
    pub tree: Option<String>,
    /// A cut of the upstream's workspace; default its latest cut holding the tree.
    #[arg(long)]
    pub cut: Option<String>,
    /// The new lane's label; default sync/<cut>.
    #[arg(long)]
    pub label: Option<String>,
    /// Retry key: a repeat with the same arguments answers the first result.
    #[arg(long)]
    pub idempotency_key: Option<String>,
}

#[derive(Debug, Args)]
pub struct TreeGetArgs {
    /// The tree (path or UUID); defaults to --tree.
    pub tree: Option<String>,
    #[command(flatten)]
    pub at: At,
    /// Only entries under this prefix.
    #[arg(long)]
    pub prefix: Option<String>,
    /// At most this many entries in one answer.
    #[arg(long)]
    pub limit: Option<u32>,
    /// Start at this entry (from a previous answer's next_offset).
    #[arg(long)]
    pub offset: Option<u64>,
    /// Follow next_offset and answer every entry.
    #[arg(long, conflicts_with = "offset")]
    pub all: bool,
}

#[derive(Debug, Args)]
pub struct TreeGrepArgs {
    /// A literal to find.
    #[arg(required_unless_present = "regex")]
    pub pattern: Option<String>,
    /// A JavaScript regular expression instead of a literal.
    #[arg(long, conflicts_with = "pattern")]
    pub regex: Option<String>,
    #[command(flatten)]
    pub at: At,
    /// Only paths a glob matches (repeatable).
    #[arg(long = "glob", value_name = "GLOB")]
    pub globs: Vec<String>,
    /// Lines of context, 0 to 5.
    #[arg(long, short = 'C')]
    pub context: Option<u8>,
    /// Match case exactly (literal and regex).
    #[arg(long)]
    pub case_sensitive: bool,
    /// At most this many matches in one answer.
    #[arg(long)]
    pub limit: Option<u32>,
    /// Continue a previous scan.
    #[arg(long)]
    pub cursor: Option<String>,
}

#[derive(Debug, Args)]
pub struct MaterializeArgs {
    /// The directory to write; refused when not empty unless --replace.
    pub dir: PathBuf,
    #[command(flatten)]
    pub at: At,
    /// Replace a non-empty directory.
    #[arg(long)]
    pub replace: bool,
    /// Leave files read-only.
    #[arg(long)]
    pub read_only: bool,
    /// Also fetch the entries of each submodule link's referenced cut.
    #[arg(long)]
    pub recurse: bool,
    /// How many references deep --recurse follows (1 to 8).
    #[arg(long, requires = "recurse")]
    pub depth: Option<u8>,
    /// Only entries under this prefix (the manifest digest is then not recomputed).
    #[arg(long)]
    pub path_prefix: Option<String>,
    /// Answer only if the tree's surface is this one (code, adr, public-docs, internal).
    #[arg(long)]
    pub surface: Option<String>,
    /// Only the files this perspective holds (perspectives.list), at their paths with its root stripped; not with --lane or --surface. The manifest digest is then not recomputed, and `carbon patch` from this copy needs --base <revision> or --expect for a whole-entry write.
    #[arg(long, conflicts_with_all = ["lane", "surface"])]
    pub perspective: Option<String>,
    /// With --lane: read the lane through this checkpoint (lanes.set_checkpoint), as though it ended there. The answer must name the checkpoint, or nothing is written.
    #[arg(long, requires = "lane")]
    pub through: Option<String>,
    /// Parallel downloads.
    #[arg(long, default_value_t = 8)]
    pub jobs: usize,
    /// Write no .carbon/materialized.json; `carbon patch` from this copy then needs --base <revision> or --expect.
    #[arg(long)]
    pub no_marker: bool,
}

#[derive(Debug, Subcommand)]
pub enum BlobCmd {
    /// A blob's bytes, verified against its SHA-256 (blobs.get).
    Get {
        /// The blob's SHA-256 (64 hex characters).
        sha256: String,
        /// Write to this file instead of stdout.
        #[arg(long, short = 'o')]
        output: Option<PathBuf>,
    },
}

#[derive(Debug, Args)]
pub struct PatchArgs {
    /// The lane the patch is stored on.
    #[arg(long)]
    pub lane: String,
    /// What the change is for: the changeset's message.
    #[arg(long)]
    pub intent: String,
    /// Write an entry from a file's bytes: <entry_path>=@<file> (repeatable).
    #[arg(long = "upsert", id = "upsert", value_name = "PATH=@FILE")]
    pub upsert: Vec<String>,
    /// Drop an entry (repeatable).
    #[arg(long = "remove", id = "remove", value_name = "PATH")]
    pub remove: Vec<String>,
    /// Rename an entry: <from>=<to> (repeatable).
    #[arg(long = "move", id = "move", value_name = "FROM=TO")]
    pub moves: Vec<String>,
    /// Substitute text in an entry; pairs with the next --old and --new.
    #[arg(long = "replace", id = "replace", value_name = "PATH", requires_all = ["old", "new"])]
    pub replace: Vec<String>,
    /// The text --replace finds; it must occur once.
    #[arg(long = "old", id = "old", allow_hyphen_values = true)]
    pub old: Vec<String>,
    /// The text --replace writes.
    #[arg(long = "new", id = "new", allow_hyphen_values = true)]
    pub new: Vec<String>,
    /// The mode of an upserted entry: <entry_path>=<100644|100755|120000>.
    #[arg(long = "mode", id = "mode", value_name = "PATH=MODE")]
    pub mode: Vec<String>,
    /// Write a submodule link (mode 160000) to another tree at a cut:
    /// <entry_path>=tree:<workspace>/<tree>@<cut> (repeatable). Guarded like
    /// --upsert, by the materialize marker or --expect; the server holds no
    /// hash for a link, so --expect PATH=absent names a link and an absence
    /// alike.
    #[arg(
        long = "submodule",
        id = "submodule",
        value_name = "PATH=tree:WS/TREE@CUT"
    )]
    pub submodule: Vec<String>,
    /// Operations in trees.apply_patch's own JSON shape, from a file.
    #[arg(long, conflicts_with_all = ["upsert", "remove", "move", "replace", "mode", "submodule"])]
    pub ops: Option<PathBuf>,
    /// Predict each operation; write nothing.
    #[arg(long)]
    pub dry_run: bool,
    /// Refuse unless the tree's current revision is this one.
    #[arg(long)]
    pub expected_revision: Option<u64>,
    /// What an entry held when you read it: <path>=<sha256|absent> (repeatable).
    /// Overrides --base and the materialize marker; the server refuses the
    /// patch if the lane now holds something else.
    #[arg(long = "expect", value_name = "PATH=SHA256|absent")]
    pub expect: Vec<String>,
    /// The trunk revision your copy was read at, for a copy with no
    /// materialize marker (`materialize --no-marker`, or files from
    /// elsewhere): each whole entry the patch replaces, removes or moves
    /// names what that revision held. Overrides the marker.
    #[arg(long, value_name = "REVISION")]
    pub base: Option<u64>,
    /// Retry key: a repeat with the same arguments answers the first result.
    #[arg(long)]
    pub idempotency_key: Option<String>,
}

#[derive(Debug, Subcommand)]
pub enum LaneCmd {
    /// The workspace's lanes, newest first (lanes.list).
    List {
        /// open (the default), landed, merged, abandoned, or all.
        #[arg(long, value_parser = ["open", "landed", "merged", "abandoned", "all"])]
        status: Option<String>,
        /// Only the lanes this user (UUID) opened.
        #[arg(long)]
        actor: Option<String>,
        /// Only the lanes this AEGIS execution opened.
        #[arg(long)]
        execution: Option<String>,
    },
    /// Open a lane (lanes.create).
    Create {
        /// The new lane's label, e.g. feat/x (lowercase, slash-separated segments).
        label: String,
        /// The one user whose writes and landing the lane takes.
        #[arg(long)]
        owner: Option<String>,
    },
    /// A lane's status, patches and conflicts (lanes.get).
    Get {
        /// The lane's label (or --id).
        #[arg(required_unless_present = "id")]
        label: Option<String>,
        /// The lane's id instead of its label.
        #[arg(long)]
        id: Option<String>,
        /// Among lanes sharing a label: open, landed, merged or abandoned.
        #[arg(long)]
        status: Option<String>,
    },
    /// What a lane changes against the trunk (lanes.diff).
    Diff {
        /// The lane's label.
        label: String,
        /// At most this many changes in one answer.
        #[arg(long)]
        limit: Option<u32>,
        /// Start at this change (from a previous answer's next_offset).
        #[arg(long)]
        offset: Option<u64>,
    },
    /// A lane's conflicts, each whole (lanes.conflicts).
    Conflicts {
        /// The lane's label.
        label: String,
        /// At most this many conflicts in one answer.
        #[arg(long)]
        limit: Option<u32>,
        /// Start at this conflict (from a previous answer's next_offset).
        #[arg(long)]
        offset: Option<u64>,
    },
    /// Resolve one conflicting tree patch (lanes.resolve): the entries it
    /// names are rewritten against the trunk, and every other entry of the
    /// patch is carried unchanged. The old patch stays on the lane. Page,
    /// atom, library and move resolutions go through `carbon call`.
    Resolve {
        /// The conflicting patch's id, as `carbon lane conflicts` gives it.
        patch_id: String,
        /// The trunk revision you computed the resolution from, or `none`
        /// when the trunk held none: refused when the trunk changed a file
        /// the resolution writes since.
        #[arg(long, value_name = "REVISION|none")]
        computed_against: String,
        /// Why this resolution: kept on the new patch. lanes.resolve
        /// requires one.
        #[arg(long)]
        note: String,
        /// Substitute text in an entry; pairs with the next --old and --new.
        #[arg(long = "replace", value_name = "PATH", requires_all = ["old", "new"])]
        replace: Vec<String>,
        /// The text --replace finds; it must occur once.
        #[arg(long = "old", allow_hyphen_values = true)]
        old: Vec<String>,
        /// The text --replace writes.
        #[arg(long = "new", allow_hyphen_values = true)]
        new: Vec<String>,
        /// Write an entry from a file's bytes, stored as a blob first:
        /// <entry_path>=@<file> (repeatable).
        #[arg(long = "upsert", value_name = "PATH=@FILE")]
        upsert: Vec<String>,
        /// The mode of an upserted entry: <entry_path>=<100644|100755|120000>.
        #[arg(long = "mode", value_name = "PATH=MODE")]
        mode: Vec<String>,
        /// Remove an entry (repeatable).
        #[arg(long = "remove", value_name = "PATH")]
        remove: Vec<String>,
        /// Take an entry the patch writes out of it (repeatable).
        #[arg(long = "drop", value_name = "PATH")]
        drop: Vec<String>,
        /// Retry key: a repeat with the same arguments answers the first result.
        #[arg(long)]
        idempotency_key: Option<String>,
    },
    /// What moved under a lane since its patches were taken, and its
    /// conflicts: each with the trunk changesets since (their intents) and the
    /// trunk's diff (lanes.conflicts with include_moved).
    Review {
        /// The lane's label.
        label: String,
        /// Leave out the diffs.
        #[arg(long)]
        no_diff: bool,
        /// At most this many items in one answer.
        #[arg(long)]
        limit: Option<u32>,
        /// Start at this item (from a previous answer's next_offset).
        #[arg(long)]
        offset: Option<u64>,
    },
    /// Approve a lane as yourself (lanes.approve), or as a check through a
    /// token labelled with the check's name, at the lane's composition now.
    Approve {
        /// The lane's label.
        label: String,
        /// Report a failure: it satisfies nothing and is shown with its note.
        #[arg(long)]
        failure: bool,
        /// The composition you reviewed or tested (64 hex): a lane branch's
        /// Carbon-Composition trailer. Refused when the lane is no longer at it.
        #[arg(long, value_name = "HEX")]
        composition_hash: Option<String>,
        /// Why you approve: kept with the approval.
        #[arg(long)]
        note: Option<String>,
    },
    /// Replay a lane onto the trunk as one changeset (lanes.land).
    Land {
        /// The lane's label.
        label: String,
        /// What the change is for: the landed changeset's message.
        #[arg(long)]
        intent: String,
        /// Check that the lane would land; land nothing.
        #[arg(long)]
        dry_run: bool,
        /// A workspace admin's waiver of a landing rule (R5.37b): a
        /// .landing-rules row by line, trunk_clearance, fork_clearance, or all.
        /// Repeat for several; needs --override-reason.
        #[arg(long = "override", value_name = "ROW", requires = "override_reason")]
        override_rows: Vec<String>,
        /// Why the rules are waived, one line: kept on the changeset intent, the
        /// audit row and the webhook.
        #[arg(long, value_name = "REASON", requires = "override_rows")]
        override_reason: Option<String>,
        /// The composition hash you tested (Carbon SCM R5.35): refused when the
        /// lane or the trunk under it changed since. Default: the one recorded
        /// by a materialized copy of the lane at or above this directory.
        #[arg(long, value_name = "HEX", conflicts_with = "no_expect")]
        expect: Option<String>,
        /// Send no composition hash: the landing is not checked against what
        /// you tested.
        #[arg(long)]
        no_expect: bool,
        /// Retry key: a repeat with the same arguments answers the first result.
        #[arg(long)]
        idempotency_key: Option<String>,
    },
    /// Abandon a lane (lanes.abandon).
    Abandon {
        /// The lane's label.
        label: String,
        /// Why the lane is abandoned: kept on the lane.
        #[arg(long)]
        reason: String,
    },
}

#[derive(Debug, Subcommand)]
pub enum ClearanceCmd {
    /// Ask for clearance to land an open lane (clearances.request); one open
    /// request per lane. With --upstream, from a lane on a fork, ask on the
    /// fork's upstream; asking again pushes what the lane changed since.
    Request(ClearanceRequestArgs),
}

#[derive(Debug, Args)]
pub struct ClearanceRequestArgs {
    /// The open lane (label or id).
    pub lane: String,
    /// The request's title; optional only with --upstream, where pushing
    /// again takes none.
    #[arg(long, required_unless_present = "upstream")]
    pub title: Option<String>,
    /// The request's description (Markdown).
    #[arg(long)]
    pub description: Option<String>,
    /// A reviewer to add, by user id (repeatable); with --upstream, a member
    /// of the upstream's workspace.
    #[arg(long = "reviewer", value_name = "USER_ID")]
    pub reviewers: Vec<String>,
    /// From a lane on a fork: request clearance on the fork's upstream, or
    /// push the lane's change to the open request there.
    #[arg(long)]
    pub upstream: bool,
    /// Retry key: a repeat with the same arguments answers the first result.
    #[arg(long)]
    pub idempotency_key: Option<String>,
}

#[derive(Debug, Args)]
#[command(args_conflicts_with_subcommands = true)]
pub struct CutArgs {
    /// The cut naming the snapshot of the whole workspace; required. A cut
    /// never moves: the same name over the same state answers that cut
    /// (`replayed`), and over a moved state is refused.
    pub name: Option<String>,
    /// Name this prepared candidate (snapshots.prepare) instead of taking a
    /// new snapshot: refused until every `.cut-rules` row matching its cut
    /// name is satisfied. NAME must be the candidate's.
    #[arg(long, value_name = "SNAPSHOT_ID")]
    pub candidate: Option<String>,
    #[command(subcommand)]
    pub cmd: Option<CutCmd>,
}

#[derive(Debug, Subcommand)]
pub enum CutCmd {
    /// Notes between two cuts, from changeset intents (cuts.notes).
    Notes {
        /// Where the notes end, inclusive (cut name or snapshot id).
        #[arg(long)]
        to: String,
        /// Where they start, exclusive; default the workspace's first changeset.
        #[arg(long)]
        from: Option<String>,
        /// Only changesets touching paths these globs match (repeatable).
        #[arg(long = "glob", value_name = "GLOB")]
        globs: Vec<String>,
        /// At most this many notes in one answer.
        #[arg(long)]
        limit: Option<u32>,
        /// Start at this note (from a previous answer's next_offset).
        #[arg(long)]
        offset: Option<u64>,
    },
    /// Prepare a candidate for a cut that `.cut-rules` gates
    /// (snapshots.prepare): a sealed snapshot that names no cut until it is
    /// approved and named with `carbon cut <name> --candidate <id>`.
    Prepare {
        /// The cut name the candidate is prepared for.
        name: String,
    },
    /// Approve a prepared candidate (snapshots.approve), bound to its
    /// manifest hash: as yourself, as a gate's execution, or as a check
    /// through a token labelled with the check's name.
    Approve {
        /// The candidate's snapshot id, from `carbon cut prepare`.
        candidate: String,
        /// Report a failure: it satisfies nothing and is shown with its note.
        #[arg(long)]
        failure: bool,
        /// Why, 1 to 1,024 characters.
        #[arg(long)]
        note: Option<String>,
    },
    /// The workspace's cuts, newest first (cuts.list).
    List {
        /// At most this many cuts in one answer.
        #[arg(long)]
        limit: Option<u32>,
        /// Start at this cut (from a previous answer's next_offset).
        #[arg(long)]
        offset: Option<u64>,
    },
}

#[derive(Debug, Subcommand)]
pub enum ArchiveCmd {
    /// Render a revision or cut into the git archive (archives.render).
    Render {
        /// Render the revision this cut holds, and tag it nn/<cut>.
        #[arg(long, conflicts_with = "revision")]
        cut: Option<String>,
        /// Render this revision of the tree.
        #[arg(long)]
        revision: Option<u64>,
        /// Run this prepared, approved render (`carbon archive prepare render`):
        /// what it is bound to renders, once. Required where an
        /// `.archive-rules` row matches.
        #[arg(long, value_name = "PENDING_ID", conflicts_with_all = ["cut", "revision"])]
        pending: Option<String>,
    },
    /// Queue a push of the archive to its remote (archives.push); with
    /// --wait, follow the pushed cut's Actions runs to the end.
    Push {
        /// Force-push a re-render of the whole history (admin; see the tool's notes).
        #[arg(long, requires = "expect_remote_main")]
        rewrite_history: bool,
        /// With --rewrite-history: the remote's current main (40 hex).
        #[arg(long)]
        expect_remote_main: Option<String>,
        /// Run this prepared, approved push (`carbon archive prepare push`):
        /// the refs it is bound to are pushed, once. Required where an
        /// `.archive-rules` row matches.
        #[arg(long, value_name = "PENDING_ID", conflicts_with = "rewrite_history")]
        pending: Option<String>,
        /// With --wait: the cut to follow; default the newest cut rendered for the tree.
        #[arg(long, requires = "wait")]
        cut: Option<String>,
        #[command(flatten)]
        wait: WaitArgs,
    },
    /// Render a cut and push it, for one or more trees: `archives.render`
    /// then `archives.push` per tree; with --wait, follow every deploy.
    Publish {
        /// The cut to publish (snapshots.cut makes it; a cut never moves).
        #[arg(long)]
        cut: String,
        /// The trees to publish; default --tree / CARBON_TREE.
        #[arg(value_name = "TREE")]
        trees: Vec<String>,
        #[command(flatten)]
        wait: WaitArgs,
    },
    /// Prepare a render or push that `.archive-rules` gates
    /// (archives.prepare): a pending bound to exactly what it will do, run
    /// once approved with `carbon archive render|push --pending <id>`.
    Prepare {
        /// What to prepare: a render (bound to a revision or cut) or a push
        /// (bound to the remote and the refs it would send).
        #[arg(value_parser = ["render", "push"])]
        action: String,
        /// A render: the cut whose revision it renders.
        #[arg(long, conflicts_with = "revision")]
        cut: Option<String>,
        /// A render: the revision it renders; default the trunk's latest.
        #[arg(long)]
        revision: Option<u64>,
    },
    /// Approve or reject a pending render or push (archives.approve): as
    /// yourself, as a gate's execution, or as a check through a token
    /// labelled with the check's name.
    Approve {
        /// The pending's id, from `carbon archive prepare`.
        pending: String,
        /// Report a failure: from a named approver it rejects the pending
        /// for good; from a gate or a check it satisfies nothing.
        #[arg(long)]
        failure: bool,
        /// Why, 1 to 1,024 characters.
        #[arg(long)]
        note: Option<String>,
    },
    /// Pending renders and pushes, newest first (archives.pending): the
    /// tree's with --tree / CARBON_TREE, else every tree's.
    Pending {
        /// Only those in this state.
        #[arg(long, value_parser = ["waiting", "rejected", "ran", "superseded"])]
        state: Option<String>,
        /// Only the waiting ones a matching row still needs this member's
        /// approval on (a user id).
        #[arg(long, value_name = "USER_ID")]
        awaiting: Option<String>,
        /// At most this many, 1 to 200.
        #[arg(long)]
        limit: Option<u32>,
    },
    /// Re-render from empty and compare with the caches (archives.verify).
    Verify {
        /// Verify the archive as of this cut.
        #[arg(long, conflicts_with = "revision")]
        cut: Option<String>,
        /// Verify the archive as of this revision.
        #[arg(long)]
        revision: Option<u64>,
    },
    /// The GitHub Actions runs of a pushed cut (archives.deploy_status);
    /// with --wait, until they finish.
    DeployStatus {
        /// The cut; default the newest cut rendered for the tree.
        #[arg(long)]
        cut: Option<String>,
        #[command(flatten)]
        wait: WaitArgs,
    },
}

/// Following a deploy to its end.
#[derive(Debug, Clone, Args)]
pub struct WaitArgs {
    /// Follow the cut's Actions runs until they finish; exit 1 if any fails.
    #[arg(long)]
    pub wait: bool,
    /// Give up after this long (90s, 30m, 1h).
    #[arg(long, value_name = "DURATION", default_value = "30m", value_parser = deploy::parse_duration)]
    pub timeout: std::time::Duration,
    /// How often to read the deploy status.
    #[arg(long, value_name = "DURATION", default_value = "5s", value_parser = deploy::parse_duration)]
    pub interval: std::time::Duration,
    /// Give up on a cut that shows no runs at all for this long.
    #[arg(long, value_name = "DURATION", default_value = "3m", value_parser = deploy::parse_duration)]
    pub no_runs_grace: std::time::Duration,
}

#[derive(Debug, Subcommand)]
pub enum SealCmd {
    /// Verify offline: a directory's manifest digest, a commit's Carbon-*
    /// trailers, a seal's hash and Ed25519 signature.
    Verify(SealVerifyArgs),
}

#[derive(Debug, Args)]
pub struct SealVerifyArgs {
    /// A materialized directory, or a git mirror's checkout (.git is skipped).
    pub dir: Option<PathBuf>,
    /// The manifest digest the directory must have.
    #[arg(long, value_name = "SHA256")]
    pub manifest: Option<String>,
    /// A saved `carbon materialize --json` report, or trees.get / trees.materialize answer.
    #[arg(long, value_name = "FILE")]
    pub manifest_file: Option<PathBuf>,
    /// A raw commit object (`git cat-file commit HEAD > c`); `-` reads stdin.
    #[arg(long, value_name = "FILE")]
    pub commit: Option<PathBuf>,
    /// The commit's expected object id.
    #[arg(long, requires = "commit")]
    pub commit_id: Option<String>,
    /// Seal fields as JSON, bare or as {"fields", "seal_hash", "signature", "public_key", "key_id"}.
    #[arg(long, value_name = "FILE")]
    pub seal_file: Option<PathBuf>,
    /// The seal hash the fields must hash to.
    #[arg(long, requires = "seal_file")]
    pub seal_hash: Option<String>,
    /// Ed25519 signature over the seal bytes (hex or base64).
    #[arg(long, requires = "seal_file")]
    pub signature: Option<String>,
    /// The signing key's 32-byte public key (hex or base64), obtained out of band.
    #[arg(long, requires = "seal_file")]
    pub public_key: Option<String>,
    /// The key id the seal names (first 16 hex of SHA-256 of the public key).
    #[arg(long, requires = "seal_file")]
    pub key_id: Option<String>,
}

#[derive(Debug, Args)]
pub struct CallArgs {
    /// The tool, as tools/list names it (e.g. trees.get).
    pub tool: String,
    /// Arguments as a JSON object, sent as given; `workspace` and `instance`
    /// are added only where the tool declares them and they are absent.
    pub arguments: Option<String>,
    /// Read the arguments from a file (`-` for stdin).
    #[arg(long, conflicts_with = "arguments", value_name = "FILE")]
    pub args_file: Option<PathBuf>,
}

fn parse_grant(raw: &str) -> std::result::Result<String, String> {
    if config::is_grant_id(raw) {
        Ok(raw.to_string())
    } else {
        Err("a seat grant is named by its UUID (Settings › Agent grants)".to_string())
    }
}

fn parse_profile(raw: &str) -> std::result::Result<String, String> {
    auth::check_profile(raw)
        .map(|()| raw.to_string())
        .map_err(|e| e.to_string())
}

fn parse_session(raw: &str) -> std::result::Result<String, String> {
    auth::check_session(raw)
        .map(|()| raw.to_string())
        .map_err(|e| e.to_string())
}

/// The resolved flags and config for one invocation.
pub struct Ctx {
    /// The chosen profile (ADR-0011 D3) and its own settings.
    profile: String,
    /// The named session a grant-backed profile acts in (zaru ITEM-1065).
    session: Option<String>,
    settings: Settings,
    server_flag: Option<String>,
    server_from_cli: bool,
    workspace_from_cli: bool,
    instance_from_cli: bool,
    workspace: Option<String>,
    instance: Option<String>,
    tree: Option<String>,
    token_stdin: bool,
    json: bool,
    debug: bool,
    ignore_version: bool,
    config: Config,
    config_path: Option<PathBuf>,
}

impl Ctx {
    fn server(&self) -> String {
        self.server_flag
            .clone()
            .filter(|s| !s.trim().is_empty())
            .or_else(|| self.settings.server.clone())
            .map(|s| mcp::normalize_server(&s))
            .unwrap_or_else(|| mcp::DEFAULT_SERVER.to_string())
    }

    fn profile(&self) -> Option<&str> {
        Some(self.profile.as_str())
    }

    fn profile_name(&self) -> &str {
        &self.profile
    }

    /// " (profile <name>)" for a named profile, empty for the default one.
    fn profile_note(&self) -> String {
        if self.profile == auth::DEFAULT_PROFILE {
            String::new()
        } else {
            format!(" (profile {})", self.profile)
        }
    }

    fn config_path(&self) -> Result<PathBuf> {
        self.config_path
            .clone()
            .ok_or_else(|| anyhow!("no config directory on this platform; set CARBON_CONFIG"))
    }

    fn workspace(&self) -> Result<String> {
        self.workspace
            .clone()
            .filter(|w| !w.trim().is_empty())
            .or_else(|| self.settings.workspace.clone())
            .ok_or_else(|| {
                anyhow!(
                    "no workspace: pass --workspace <uuid|slug>, set CARBON_WORKSPACE, or run `carbon config set workspace <uuid>`; carbon never uses the token's shared current-workspace pointer"
                )
            })
    }

    fn instance(&self) -> Option<String> {
        self.instance
            .clone()
            .or_else(|| self.settings.instance.clone())
    }

    fn tree(&self, positional: Option<&str>) -> Result<String> {
        positional
            .map(str::to_owned)
            .or_else(|| self.tree.clone())
            .ok_or_else(|| anyhow!("no tree: pass --tree <path|uuid> or set CARBON_TREE"))
    }

    async fn client(&self) -> Result<McpClient> {
        let server = self.server();
        if let Some(grant) = self.settings.grant.as_deref() {
            return Ok(self.grant_client(&server, grant).await?.0);
        }
        // A spawned child's profile: the token its broker holds now, and
        // never any other credential (Carbon Forge ADR-0234 D4.1).
        if let Some(socket) = self.settings.broker.as_deref() {
            let token = crate::broker::fetch(std::path::Path::new(socket)).await?;
            if self.debug {
                eprintln!("# server {server}; token from the child's broker at {socket}");
            }
            return Ok(McpClient::new(ClientOptions {
                endpoint: server,
                token: Some(token),
                debug: self.debug,
                ignore_version: self.ignore_version,
            })?);
        }
        let resolved = auth::resolve(&server, self.profile(), self.token_stdin).await?;
        if self.debug {
            eprintln!("# server {server}; token from {}", resolved.source);
            if let Some(e) = &resolved.keychain_error {
                eprintln!("# keychain: {e}");
            }
        }
        let token = resolved.for_request(&server)?;
        Ok(McpClient::new(ClientOptions {
            endpoint: server,
            token,
            debug: self.debug,
            ignore_version: self.ignore_version,
        })?)
    }

    /// A grant-backed profile's client and the token it acts with (carbon-scm
    /// spec R13.16, R13.17): the token it holds under this grant while more
    /// than a minute is left, else one exchanged now. A held token the server
    /// refuses is dropped and exchanged for once.
    async fn grant_client(&self, server: &str, grant: &str) -> Result<(McpClient, auth::Held)> {
        let make = |held: auth::Held| -> Result<(McpClient, auth::Held)> {
            let client = McpClient::new(ClientOptions {
                endpoint: server.to_string(),
                token: Some(held.token.clone()),
                debug: self.debug,
                ignore_version: self.ignore_version,
            })?;
            Ok((client, held))
        };
        if let Some(held) = auth::held_get(server, &self.profile, self.session.as_deref(), grant)
            .await
            .filter(|h| h.fresh(crate::oauth::now()))
        {
            if self.debug {
                eprintln!("# server {server}; the token held under seat grant {grant}");
            }
            let (client, held) = make(held)?;
            let checked = client.initialize().await.map(|_| ());
            match checked {
                Ok(()) => return Ok((client, held)),
                Err(e) if e.is_auth() => {
                    auth::held_delete(server, &self.profile, self.session.as_deref()).await;
                }
                Err(e) => return Err(e.into()),
            }
        }
        let held = exchange(self, server, grant).await?;
        make(held)
    }

    async fn session_in(&self, workspace: String) -> Result<Session> {
        note_workspace(&workspace);
        let client = self.client().await?;
        Ok(Session::new(client, workspace, self.instance()))
    }

    /// A session in the resolved workspace; refused before any network call
    /// when no workspace is known.
    async fn session(&self) -> Result<Session> {
        let ws = self.workspace()?;
        self.session_in(ws).await
    }
}

/// The stack the CLI runs on. Windows gives a process's main thread 1 MiB,
/// and a debug build's `carbon reference` needs more than that there (between
/// 1 and 2 MiB at 3.1.0): the parser and the one future that runs every
/// command live on it. 8 MiB is the main stack Linux gives, the same on every
/// platform.
pub const STACK_BYTES: usize = 8 * 1024 * 1024;

/// The binary's entry point: the CLI runs on a thread with [`STACK_BYTES`]
/// of stack, not on the platform's main thread.
pub fn main() -> ExitCode {
    let thread = std::thread::Builder::new()
        .name("main".into())
        .stack_size(STACK_BYTES)
        .spawn(run_main);
    match thread {
        Ok(handle) => match handle.join() {
            Ok(code) => code,
            Err(panic) => std::panic::resume_unwind(panic),
        },
        Err(e) => {
            eprintln!("error: cannot start the CLI's thread: {e}");
            ExitCode::from(EXIT_ERROR)
        }
    }
}

fn run_main() -> ExitCode {
    let mut command = Cli::command();
    let found = crate::extension::list(crate::extension::path_var().as_deref());
    if !found.is_empty() {
        command = command.after_help(crate::extension::help(&found));
    }
    let matches = match command.try_get_matches() {
        Ok(m) => m,
        Err(e) => {
            let _ = e.print();
            return match e.kind() {
                clap::error::ErrorKind::DisplayHelp | clap::error::ErrorKind::DisplayVersion => {
                    ExitCode::SUCCESS
                }
                _ => ExitCode::from(EXIT_USAGE),
            };
        }
    };
    let cli = match Cli::from_arg_matches(&matches) {
        Ok(c) => c,
        Err(e) => {
            let _ = e.print();
            return ExitCode::from(EXIT_USAGE);
        }
    };
    // With no `carbon-<name>` on PATH, an unknown command fails as it always
    // has: the parser's own error, with its suggestions, exit 2.
    if let Command::External(args) = &cli.command {
        let name = args.first().and_then(|n| n.to_str()).unwrap_or("");
        if crate::extension::find(name, crate::extension::path_var().as_deref()).is_none() {
            let e = crate::extension::unknown_command_error(name);
            let _ = e.print();
            return ExitCode::from(EXIT_USAGE);
        }
    }
    let json_errors = cli.json;
    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(r) => r,
        Err(e) => {
            eprintln!("error: cannot start the runtime: {e}");
            return ExitCode::from(EXIT_ERROR);
        }
    };
    let result = runtime.block_on(async {
        match run(cli, &matches).await {
            Err(e) => Err(crate::release::explain(e).await),
            ok => ok,
        }
    });
    // A keychain call that stalled past its bound (zaru ITEM-943) still holds
    // a blocking thread; the run ends without waiting for it.
    runtime.shutdown_background();
    match result {
        Ok(code) => code,
        Err(e) => {
            report_error(&e, json_errors);
            if is_verification_failure(&e) {
                ExitCode::from(EXIT_VERIFY)
            } else {
                ExitCode::from(EXIT_ERROR)
            }
        }
    }
}

fn is_verification_failure(e: &anyhow::Error) -> bool {
    e.chain()
        .any(|c| c.downcast_ref::<MaterializeError>().is_some())
}

fn report_error(e: &anyhow::Error, as_json: bool) {
    let message = format!("{e:#}");
    if as_json {
        let mut v = json!({ "error": message });
        if let Some(McpError::Tool { result, .. }) = e.downcast_ref::<McpError>() {
            v["result"] = result.clone();
        }
        // The major-version refusal's stable code and fields (ADR-0004 D4,
        // as amended 2026-12-19), beside the message, on the one channel
        // every error uses.
        if let Some(r) = e.downcast_ref::<crate::release::Refusal>() {
            if let (Some(obj), Value::Object(fields)) = (v.as_object_mut(), r.fields()) {
                obj.extend(fields);
            }
        }
        println!("{}", output::json(&v));
    }
    eprintln!("error: {message}");
    if e.chain()
        .any(|c| c.downcast_ref::<McpError>().is_some_and(McpError::is_auth))
    {
        eprintln!(
            "hint: the server refused the credentials; run `carbon auth login`, set CARBON_TOKEN, or pass --token-stdin"
        );
        eprintln!(
            "hint: a credential reaches only what its scope allows; `carbon auth status --check` shows how you are signed in, and `carbon config show` names the server in use"
        );
    }
    if e.chain().any(|c| {
        c.downcast_ref::<McpError>()
            .is_some_and(McpError::is_out_of_reach)
    }) {
        eprintln!(
            "hint: this token's permissions don't reach that workspace; `carbon auth status --check` shows how you are signed in. Widen the token's reach in Carbon Forge (Settings, API tokens), or use a credential that reaches it"
        );
        if let Some(line) = reach_line() {
            eprintln!("hint: {line}");
        }
    }
}

/// What a refusal of a workspace out of reach names (carbon-scm ITEM-4,
/// spec 0.5): the profile and server this run used, the workspace it acted
/// in, and the configured profiles set to that workspace, read from the
/// config with no server call.
struct Reach {
    profile: String,
    server: String,
    workspace: std::sync::Mutex<Option<String>>,
    /// Every configured profile: its name, workspace and server.
    profiles: Vec<(String, Option<String>, String)>,
}

static REACH: std::sync::OnceLock<Reach> = std::sync::OnceLock::new();

/// Record the workspace a call is about to act in.
fn note_workspace(workspace: &str) {
    if let Some(r) = REACH.get() {
        if let Ok(mut w) = r.workspace.lock() {
            *w = Some(workspace.to_string());
        }
    }
}

/// The sentence naming what an out-of-reach refusal was about, when known.
fn reach_line() -> Option<String> {
    let r = REACH.get()?;
    let w = r.workspace.lock().ok()?.clone()?;
    let set: Vec<String> = r
        .profiles
        .iter()
        .filter(|(name, ws, _)| *name != r.profile && ws.as_deref() == Some(w.as_str()))
        .map(|(name, _, server)| format!("`{name}` at {server}"))
        .collect();
    let others = if set.is_empty() {
        format!("no configured profile is set to workspace {w}")
    } else {
        format!(
            "profiles set to workspace {w}: {} (pass --profile <name>)",
            set.join(", ")
        )
    };
    Some(format!(
        "workspace {w} is out of reach of profile `{}` at {}; {others}",
        r.profile, r.server
    ))
}

/// Run a parsed command line.
pub async fn run(cli: Cli, matches: &ArgMatches) -> Result<ExitCode> {
    let config_path = config::default_path();
    let config = config::load(config_path.as_deref())?;
    // zaru ITEM-1069: where each profile keeps its credentials.
    auth::set_profile_stores(
        config
            .names()
            .into_iter()
            .filter_map(|n| {
                let store = config.settings(&n)?.token_store?;
                Some((n, store))
            })
            .collect(),
    );
    // `grant request` acts with its --via profile's credential; its
    // --profile names the profile it makes, which does not exist yet.
    let profile = match &cli.command {
        Command::Grant {
            cmd: GrantCmd::Request(a),
        } => a
            .via
            .clone()
            .unwrap_or_else(|| auth::DEFAULT_PROFILE.to_string()),
        _ => config.chosen(cli.profile.as_deref()),
    };
    let grant_profile = match &cli.command {
        Command::Grant {
            cmd: GrantCmd::Request(a),
        } => Some(
            cli.profile
                .clone()
                .filter(|_| matches.value_source("profile") == Some(ValueSource::CommandLine))
                .unwrap_or_else(|| a.seat.clone()),
        ),
        _ => None,
    };
    // A profile never made is refused before any request (ADR-0011 D4), but
    // for the commands that make one or need none.
    let needs_none = matches!(
        &cli.command,
        Command::Auth {
            cmd: AuthCmd::Login { .. } | AuthCmd::List
        } | Command::Config {
            cmd: ConfigCmd::Profiles { .. } | ConfigCmd::Path
        } | Command::Reference { .. }
            | Command::Version
            | Command::Upgrade(_)
            | Command::Changes(_)
    ) || matches!(
        &cli.command,
        Command::Api {
            cmd: ApiCmd::Diff { to: Some(t), .. }
        } if t != "server"
    );
    let settings = match config.settings(&profile) {
        Some(s) => s,
        None if needs_none => Settings::default(),
        None => bail!(config::no_profile(&profile)),
    };
    let from_cli = |id: &str| matches.value_source(id) == Some(ValueSource::CommandLine);
    let ctx = Ctx {
        profile,
        session: cli.session.clone(),
        settings,
        server_flag: cli.server.clone(),
        server_from_cli: from_cli("server"),
        workspace_from_cli: from_cli("workspace"),
        instance_from_cli: from_cli("instance"),
        workspace: cli.workspace.clone(),
        instance: cli.instance.clone(),
        tree: cli.tree.clone(),
        token_stdin: cli.token_stdin,
        json: cli.json,
        debug: cli.debug,
        ignore_version: cli.ignore_version,
        config,
        config_path,
    };
    let _ = REACH.set(Reach {
        profile: ctx.profile.clone(),
        server: ctx.server(),
        workspace: std::sync::Mutex::new(ctx.workspace().ok()),
        profiles: ctx
            .config
            .names()
            .into_iter()
            .map(|n| {
                let s = ctx.config.settings(&n).unwrap_or_default();
                let server = server_of(&s);
                (n, s.workspace, server)
            })
            .collect(),
    });
    match cli.command {
        Command::Auth { cmd } => auth_cmd(&ctx, cmd).await,
        Command::Config { cmd } => config_cmd(&ctx, cmd).await,
        Command::Version => version_cmd(&ctx).await,
        Command::Upgrade(a) => upgrade_cmd(&ctx, a).await,
        Command::Ground => {
            let s = ctx.session().await?;
            let v = s.call("cortex.ground", json!({})).await?;
            emit(ctx.json, &v, output::summary);
            Ok(ExitCode::SUCCESS)
        }
        Command::Tools => tools_cmd(&ctx).await,
        Command::Api { cmd } => api_cmd(&ctx, cmd).await,
        Command::Reference { surface } => {
            if surface {
                print!(
                    "{}",
                    crate::catalog::pretty(&crate::surface::surface(&Cli::command()))
                );
            } else {
                print!("{}", crate::reference::markdown(&Cli::command()));
            }
            ok()
        }
        Command::Changes(a) => changes_cmd(&ctx, a).await,
        Command::Tree { cmd } => match cmd {
            TreeCmd::Get(a) => tree_get(&ctx, a).await,
            TreeCmd::Grep(a) => tree_grep(&ctx, a).await,
            TreeCmd::Materialize(a) => materialize_cmd(&ctx, a).await,
            TreeCmd::Archive(a) => {
                tree_lifecycle(&ctx, "trees.archive", a.tree.as_deref(), a.note).await
            }
            TreeCmd::Unarchive(a) => {
                tree_lifecycle(&ctx, "trees.unarchive", a.tree.as_deref(), a.note).await
            }
            TreeCmd::Delete(a) => {
                tree_lifecycle(&ctx, "trees.soft_delete", a.tree.as_deref(), None).await
            }
            TreeCmd::Restore(a) => {
                tree_lifecycle(&ctx, "trees.restore", a.tree.as_deref(), None).await
            }
            TreeCmd::Fork(a) => tree_fork(&ctx, a).await,
            TreeCmd::Sync(a) => tree_sync(&ctx, a).await,
        },
        Command::Materialize(a) => materialize_cmd(&ctx, a).await,
        Command::Blob { cmd } => blob_cmd(&ctx, cmd).await,
        Command::Patch(a) => {
            let m = matches
                .subcommand_matches("patch")
                .ok_or_else(|| anyhow!("internal: no patch arguments"))?;
            patch_cmd(&ctx, a, m).await
        }
        Command::Lane { cmd } => lane_cmd(&ctx, cmd).await,
        Command::Clearance { cmd } => match cmd {
            ClearanceCmd::Request(a) => clearance_request(&ctx, a).await,
        },
        Command::Cut(a) => cut_cmd(&ctx, a).await,
        Command::Archive { cmd } => archive_cmd(&ctx, cmd).await,
        Command::Seal { cmd } => match cmd {
            SealCmd::Verify(a) => seal_verify_cmd(&ctx, a),
        },
        Command::Ledger { cmd } => match cmd {
            LedgerCmd::Import(a) => ledger_import_cmd(&ctx, a).await,
            LedgerCmd::Archive(a) => {
                ledger_lifecycle(&ctx, "ledgers.archive", &a.ledger, a.note).await
            }
            LedgerCmd::Unarchive(a) => {
                ledger_lifecycle(&ctx, "ledgers.unarchive", &a.ledger, a.note).await
            }
            LedgerCmd::Delete(a) => {
                ledger_lifecycle(&ctx, "ledgers.soft_delete", &a.ledger, None).await
            }
            LedgerCmd::Restore(a) => {
                ledger_lifecycle(&ctx, "ledgers.restore", &a.ledger, None).await
            }
        },
        Command::Seats { cmd } => match cmd {
            SeatsCmd::List(a) => seats_list_cmd(&ctx, a).await,
            SeatsCmd::Get(a) => seats_get_cmd(&ctx, a).await,
        },
        Command::Decision { cmd } => match cmd {
            DecisionCmd::Link(a) => decision_link_cmd(&ctx, a).await,
            DecisionCmd::Unlink(a) => decision_unlink_cmd(&ctx, a).await,
        },
        Command::Grounding { cmd } => match cmd {
            GroundingCmd::Patch(a) => grounding_patch_cmd(&ctx, a).await,
        },
        Command::Import { cmd } => match cmd {
            ImportCmd::Git(a) => import_git_cmd(&ctx, a).await,
        },
        Command::Grant { cmd } => match cmd {
            GrantCmd::Request(a) => {
                let name = grant_profile.expect("a grant request names its profile");
                grant_request_cmd(&ctx, a, name).await
            }
        },
        Command::Call(a) => call_cmd(&ctx, a).await,
        Command::Exec(a) => exec_cmd(&ctx, a).await,
        Command::Spawn(a) => spawn_cmd(&ctx, a).await,
        Command::Mcp { cmd } => match cmd {
            McpCmd::Proxy => mcp_proxy_cmd(&ctx).await,
        },
        Command::External(args) => extension_cmd(&ctx, args).await,
    }
}

fn ok() -> Result<ExitCode> {
    Ok(ExitCode::SUCCESS)
}

fn put(map: &mut Map<String, Value>, key: &str, v: Option<Value>) {
    if let Some(v) = v {
        map.insert(key.to_string(), v);
    }
}

fn read_input(path: &PathBuf) -> Result<Vec<u8>> {
    if path.as_os_str() == "-" {
        let mut buf = Vec::new();
        std::io::stdin().read_to_end(&mut buf)?;
        Ok(buf)
    } else {
        std::fs::read(path).with_context(|| format!("cannot read {}", path.display()))
    }
}

// ------------------------------------------------------------------ auth

async fn auth_cmd(ctx: &Ctx, cmd: AuthCmd) -> Result<ExitCode> {
    let server = ctx.server();
    match cmd {
        AuthCmd::Login {
            with_token,
            no_browser,
            note,
            no_verify,
        } => {
            if ctx.settings.broker.is_some() {
                bail!(
                    "The profile `{}` is a spawned child's, which acts with the token its broker holds; it never signs in.",
                    ctx.profile
                );
            }
            if ctx.settings.grant.is_some() {
                bail!(
                    "The profile `{}` signs in through its grant; sign in to its via profile with `carbon --profile {} auth login`.",
                    ctx.profile,
                    ctx.settings.via()
                );
            }
            use std::io::IsTerminal as _;
            if !with_token && std::io::stdin().is_terminal() {
                let now = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_secs())
                    .unwrap_or(0);
                let note = crate::oauth::login_note(
                    note.as_deref(),
                    &crate::oauth::host_name(),
                    &crate::oauth::utc_date(now),
                )?;
                let http = crate::oauth::http()?;
                let grant = crate::oauth::login(&http, &server, !no_browser, &note, |url, opened| {
                    if opened {
                        eprintln!("Opened your browser to sign in to {server}. If it did not open, visit:\n\n  {url}\n");
                    } else {
                        eprintln!("Open this URL in a browser on this machine to sign in to {server}:\n\n  {url}\n");
                    }
                    eprintln!("Waiting for the sign-in (five minutes at most)...");
                })
                .await?;
                if !no_verify {
                    let client = McpClient::new(ClientOptions {
                        endpoint: server.clone(),
                        token: Some(auth::Token::new(&grant.access_token)?),
                        debug: ctx.debug,
                        ignore_version: ctx.ignore_version,
                    })?;
                    client.list_tools().await.map_err(|e| {
                        anyhow!(e)
                            .context("the server did not accept the sign-in; nothing was stored")
                    })?;
                }
                auth::keychain_set_grant(&server, ctx.profile(), &grant).await?;
                remember_profile(ctx, &server)?;
                let v = json!({"server": server, "profile": ctx.profile_name(), "stored": true, "verified": !no_verify, "store": store_name(ctx), "kind": "oauth", "expires_at": grant.expires_at});
                emit(ctx.json, &v, |_| {
                    format!(
                        "Signed in to {server}{}; the sign-in is in {} and renews itself.",
                        ctx.profile_note(),
                        auth::store_of(ctx.profile()).label()
                    )
                });
                return ok();
            }
            let token = auth::prompt_token(&server)?;
            let mut verified = false;
            if !no_verify {
                let client = McpClient::new(ClientOptions {
                    endpoint: server.clone(),
                    token: Some(token.clone()),
                    debug: ctx.debug,
                    ignore_version: ctx.ignore_version,
                })?;
                client.list_tools().await.map_err(|e| {
                    if e.is_auth() {
                        anyhow!("the server refused the token; nothing was stored")
                    } else {
                        anyhow!(e).context("could not check the token; nothing was stored (pass --no-verify to store it unchecked)")
                    }
                })?;
                verified = true;
            }
            auth::keychain_set(&server, ctx.profile(), &token).await?;
            remember_profile(ctx, &server)?;
            let v = json!({"server": server, "profile": ctx.profile_name(), "stored": true, "verified": verified, "store": store_name(ctx)});
            emit(ctx.json, &v, |_| {
                format!(
                    "Stored a token for {server}{} in {}{}.",
                    ctx.profile_note(),
                    auth::store_of(ctx.profile()).label(),
                    if verified {
                        " (checked against the server)"
                    } else {
                        ""
                    }
                )
            });
            ok()
        }
        AuthCmd::Logout if ctx.settings.grant.is_some() => {
            // A named session drops its own token; the profile, every one it holds.
            let removed = match ctx.session.as_deref() {
                Some(s) => auth::held_delete(&server, &ctx.profile, Some(s)).await,
                None => auth::held_delete_all(&server, &ctx.profile).await,
            };
            let v = json!({"server": server, "profile": ctx.profile_name(), "removed": removed});
            emit(ctx.json, &v, |_| {
                format!(
                    "{} the token held for {server}{}; its via profile `{}` stays signed in.",
                    if removed { "Dropped" } else { "There was no" },
                    ctx.profile_note(),
                    ctx.settings.via()
                )
            });
            ok()
        }
        AuthCmd::Logout => {
            if let Ok(Some(auth::Stored::Oauth(g))) =
                auth::keychain_get(&server, ctx.profile()).await
            {
                if let Ok(http) = crate::oauth::http() {
                    crate::oauth::revoke(&http, &g).await;
                }
            }
            let removed = auth::keychain_delete(&server, ctx.profile()).await?;
            let v = json!({"server": server, "profile": ctx.profile_name(), "removed": removed});
            emit(ctx.json, &v, |_| {
                let store = auth::store_of(ctx.profile()).label();
                if removed {
                    format!(
                        "Removed the token for {server}{} from {store}.",
                        ctx.profile_note()
                    )
                } else {
                    format!(
                        "{} held no token for {server}{}.",
                        capitalized(store),
                        ctx.profile_note()
                    )
                }
            });
            ok()
        }
        AuthCmd::Status { check } => {
            // A grant-backed profile's credential is its via profile's.
            let grant = ctx.settings.grant.clone();
            let as_profile = match &grant {
                Some(_) => ctx.settings.via(),
                None => ctx.profile_name(),
            };
            let resolved = auth::resolve(&server, Some(as_profile), ctx.token_stdin).await?;
            let mut v = json!({
                "server": server,
                "profile": ctx.profile_name(),
                "workspace": ctx.workspace().ok(),
                "token_source": resolved.source,
                "keychain_error": resolved.keychain_error,
                "oauth_expires_at": resolved.oauth_expires_at,
                "carbon": env!("CARGO_PKG_VERSION"),
                "mcp_api": mcp::MCP_API_VERSION,
            });
            if let Some(g) = &grant {
                v["grant"] = json!(g);
                v["via"] = json!(ctx.settings.via());
                // zaru ITEM-1065: the label its session is exchanged under.
                v["session_label"] =
                    json!(auth::session_label(&ctx.profile, ctx.session.as_deref()));
            }
            // zaru ITEM-1069: the store this profile keeps its tokens in.
            let store = auth::store_of(ctx.profile());
            v["token_store"] = json!(store.name());
            let file_store = match store {
                auth::StoreKind::File => {
                    let f = auth::FileStore::from_env()?;
                    let p = f.protection();
                    v["token_store_protection"] = json!(p.name());
                    Some((f.dir().display().to_string(), p))
                }
                _ => None,
            };
            if check {
                let client = match &grant {
                    Some(g) => {
                        // zaru ITEM-1064: which seat and session the profile holds.
                        let (client, held) = ctx.grant_client(&server, g).await?;
                        v["seat"] = json!(held.seat);
                        v["session"] = json!(held.session);
                        client
                    }
                    None => McpClient::new(ClientOptions {
                        endpoint: server.clone(),
                        token: resolved.clone().for_request(&server)?,
                        debug: ctx.debug,
                        ignore_version: ctx.ignore_version,
                    })?,
                };
                let (server_version, verdict) = client.version_check().await?;
                let tools = client.list_tools().await?.len();
                v["server_mcp_api"] = json!(server_version);
                v["compat"] = serde_json::to_value(&verdict)?;
                v["tools"] = json!(tools);
                v["authenticated"] = json!(true);
            }
            emit(ctx.json, &v, |v| {
                let mut s = format!(
                    "server: {}\nworkspace: {}\ntoken: {}\n",
                    field(v, "server"),
                    v.get("workspace")
                        .and_then(Value::as_str)
                        .unwrap_or("(none)"),
                    resolved.source
                );
                if let Some(e) = &resolved.keychain_error {
                    s.push_str(&format!("keychain: {e}\n"));
                }
                match &file_store {
                    Some((dir, p)) => {
                        s.push_str(&format!("token store: files in {dir}, {}\n", p.label()))
                    }
                    None => s.push_str(&format!("token store: {}\n", store.label())),
                }
                if let Some(g) = &grant {
                    s.push_str(&format!(
                        "seat grant: {g}, exchanged with the credential of `{}`\n",
                        ctx.settings.via()
                    ));
                    s.push_str(&format!("session label: {}\n", field(v, "session_label")));
                    if let Some(session) = v.get("session").and_then(Value::as_str) {
                        s.push_str(&format!(
                            "seat: {}, session {session}\n",
                            v.get("seat").and_then(Value::as_str).unwrap_or("(unnamed)")
                        ));
                    }
                }
                if let Some(t) = resolved.oauth_expires_at {
                    let left = t - crate::oauth::now();
                    s.push_str(&format!(
                        "access token: renews itself; this one expires in {} min\n",
                        (left.max(0) + 59) / 60
                    ));
                }
                s.push_str(&format!("carbon {VERSION_LINE}\n"));
                if check {
                    s.push_str(&format!(
                        "server Carbon MCP API: {} ({})\ntools: {}\n",
                        v.get("server_mcp_api")
                            .and_then(Value::as_str)
                            .unwrap_or("not advertised"),
                        v["compat"]["status"].as_str().unwrap_or("?"),
                        field(v, "tools")
                    ));
                }
                s
            });
            if resolved.source == TokenSource::None && !ctx.json {
                eprintln!(
                    "No token: run `carbon auth login`, set CARBON_TOKEN, or pass --token-stdin."
                );
            }
            ok()
        }
        AuthCmd::List => auth_list(ctx).await,
        AuthCmd::Migrate { to } => auth_migrate(ctx, &server, &to).await,
    }
}

/// The profile's store as `auth login --json` names it.
fn store_name(ctx: &Ctx) -> &'static str {
    match auth::store_of(ctx.profile()) {
        auth::StoreKind::File => "file",
        _ => "os-keychain",
    }
}

fn capitalized(s: &str) -> String {
    let mut c = s.chars();
    c.next()
        .map(|f| f.to_uppercase().chain(c).collect())
        .unwrap_or_default()
}

/// `carbon auth migrate --to <store>` (zaru ITEM-1069).
async fn auth_migrate(ctx: &Ctx, server: &str, to: &str) -> Result<ExitCode> {
    let kind = if to == "file" {
        auth::StoreKind::File
    } else {
        auth::StoreKind::Keychain
    };
    let moved = auth::migrate(server, &ctx.profile, kind).await?;
    let path = ctx.config_path()?;
    let mut c = ctx.config.clone();
    c.set_key(
        &ctx.profile,
        "token_store",
        (kind == auth::StoreKind::File).then(|| "file".to_string()),
    )?;
    config::save(&path, &c)?;
    let file = auth::FileStore::from_env()?;
    let protection = (kind == auth::StoreKind::File).then(|| file.protection());
    let v = json!({
        "server": server,
        "profile": ctx.profile_name(),
        "to": kind.name(),
        "moved": moved.iter().map(|(what, f)| json!({"credential": what, "fingerprint": f})).collect::<Vec<_>>(),
        "token_store_protection": protection.map(|p| p.name()),
        "dir": file.dir().display().to_string(),
        "config": path.display().to_string(),
    });
    emit(ctx.json, &v, |_| {
        let what = if moved.is_empty() {
            "nothing to move".to_string()
        } else {
            moved
                .iter()
                .map(|(w, f)| {
                    format!(
                        "{} (fingerprint {f})",
                        if w == "sign_in" {
                            "the sign-in"
                        } else {
                            "the held token"
                        }
                    )
                })
                .collect::<Vec<_>>()
                .join(" and ")
        };
        let place = match protection {
            Some(p) => format!("files in {}, {}", file.dir().display(), p.label()),
            None => "the OS keychain".to_string(),
        };
        format!(
            "Moved {what} for {server}{} to {place}. The profile's token_store is now {} in {}.",
            ctx.profile_note(),
            kind.name(),
            path.display()
        )
    });
    ok()
}

/// `auth login` on a profile never made makes it, with the server it
/// signed in to (ADR-0011 D4).
fn remember_profile(ctx: &Ctx, server: &str) -> Result<()> {
    if ctx.config.exists(&ctx.profile) {
        return Ok(());
    }
    let path = ctx.config_path()?;
    let mut c = ctx.config.clone();
    c.create(
        &ctx.profile,
        Settings {
            server: Some(server.to_string()),
            ..Settings::default()
        },
    )?;
    config::save(&path, &c)
}

/// A profile's server: its own, else the built-in default.
fn server_of(s: &Settings) -> String {
    s.server
        .as_deref()
        .map(mcp::normalize_server)
        .unwrap_or_else(|| mcp::DEFAULT_SERVER.to_string())
}

/// How a profile is signed in, from the keychain alone: never a token.
async fn sign_in_of(server: &str, profile: &str) -> Value {
    if auth::store_of(Some(profile)) == auth::StoreKind::Off {
        return json!({"sign_in": "keychain_off"});
    }
    match auth::keychain_get(server, Some(profile)).await {
        Ok(Some(auth::Stored::Oauth(g))) => json!({"sign_in": "oauth", "expires_at": g.expires_at}),
        Ok(Some(auth::Stored::Token(_))) => json!({"sign_in": "token"}),
        Ok(None) => json!({"sign_in": "none"}),
        Err(e) => json!({"sign_in": "error", "error": e.to_string()}),
    }
}

async fn auth_list(ctx: &Ctx) -> Result<ExitCode> {
    let active = ctx.config.active().to_string();
    let mut rows = Vec::new();
    for name in ctx.config.names() {
        let s = ctx.config.settings(&name).unwrap_or_default();
        let server = server_of(&s);
        let mut row = json!({
            "name": name,
            "active": name == active,
            "server": server,
            "workspace": s.workspace,
            "instance": s.instance,
            "token_store": auth::store_of(Some(&name)).name(),
        });
        let sign_in = match &s.grant {
            Some(g) => json!({"sign_in": "grant", "grant": g, "via": s.via()}),
            None => sign_in_of(&server, &name).await,
        };
        if let (Value::Object(r), Value::Object(k)) = (&mut row, sign_in) {
            r.extend(k);
        }
        rows.push(row);
    }
    let v = json!({"active": active, "profiles": rows});
    emit(ctx.json, &v, |v| {
        let mut out = String::new();
        for p in v["profiles"].as_array().into_iter().flatten() {
            let how = match p["sign_in"].as_str().unwrap_or("") {
                "oauth" => {
                    let left = p["expires_at"].as_i64().unwrap_or(0) - crate::oauth::now();
                    format!(
                        "OAuth sign-in, access token expires in {} min",
                        (left.max(0) + 59) / 60
                    )
                }
                "token" => "token".to_string(),
                "grant" => format!(
                    "seat grant {}, exchanged with the credential of `{}`",
                    field(p, "grant"),
                    field(p, "via")
                ),
                "none" => "not signed in".to_string(),
                "keychain_off" => "keychain off (CARBON_KEYRING)".to_string(),
                _ => format!("keychain error: {}", field(p, "error")),
            };
            out.push_str(&format!(
                "{} {}: {}, workspace {}; {how}{}\n",
                if p["active"] == json!(true) { "*" } else { " " },
                field(p, "name"),
                field(p, "server"),
                p["workspace"].as_str().unwrap_or("(none)"),
                if p["token_store"] == json!("file") {
                    "; tokens in the file store"
                } else {
                    ""
                },
            ));
        }
        out
    });
    ok()
}

async fn config_cmd(ctx: &Ctx, cmd: ConfigCmd) -> Result<ExitCode> {
    let path = ctx.config_path()?;
    match cmd {
        ConfigCmd::Show => {
            let v = json!({
                "profile": ctx.profile,
                "active": ctx.config.active(),
                "server": ctx.settings.server,
                "workspace": ctx.settings.workspace,
                "instance": ctx.settings.instance,
                "grant": ctx.settings.grant,
                "via": ctx.settings.grant.as_ref().map(|_| ctx.settings.via()),
            });
            emit(ctx.json, &v, output::summary);
        }
        ConfigCmd::Path => {
            let v = json!({"path": path.display().to_string()});
            emit(ctx.json, &v, |_| path.display().to_string());
        }
        ConfigCmd::Set { key, value } => {
            let mut c = ctx.config.clone();
            c.set_key(&ctx.profile, &key, Some(value))?;
            config::save(&path, &c)?;
            emit(ctx.json, &serde_json::to_value(&c)?, |_| {
                format!("{key} set{} in {}", ctx.profile_note(), path.display())
            });
        }
        ConfigCmd::Unset { key } => {
            let mut c = ctx.config.clone();
            c.set_key(&ctx.profile, &key, None)?;
            config::save(&path, &c)?;
            emit(ctx.json, &serde_json::to_value(&c)?, |_| {
                format!("{key} cleared{} in {}", ctx.profile_note(), path.display())
            });
        }
        ConfigCmd::Profiles { cmd } => return profiles_cmd(ctx, cmd, &path).await,
    }
    ok()
}

async fn profiles_cmd(ctx: &Ctx, cmd: ProfilesCmd, path: &std::path::Path) -> Result<ExitCode> {
    let mut c = ctx.config.clone();
    match cmd {
        ProfilesCmd::List => {
            let active = c.active().to_string();
            let rows: Vec<Value> = c
                .names()
                .into_iter()
                .map(|name| {
                    let s = c.settings(&name).unwrap_or_default();
                    json!({
                        "name": name,
                        "active": name == active,
                        "server": s.server,
                        "workspace": s.workspace,
                        "instance": s.instance,
                        "grant": s.grant,
                        "via": s.grant.as_ref().map(|_| s.via()),
                    })
                })
                .collect();
            let v = json!({"active": active, "profiles": rows});
            emit(ctx.json, &v, |v| {
                let mut out = String::new();
                for p in v["profiles"].as_array().into_iter().flatten() {
                    out.push_str(&format!(
                        "{} {}: server {}, workspace {}{}\n",
                        if p["active"] == json!(true) { "*" } else { " " },
                        field(p, "name"),
                        p["server"].as_str().unwrap_or("(default)"),
                        p["workspace"].as_str().unwrap_or("(none)"),
                        match p["grant"].as_str() {
                            Some(g) => format!(", seat grant {g} via {}", field(p, "via")),
                            None => String::new(),
                        },
                    ));
                }
                out
            });
            return ok();
        }
        ProfilesCmd::Create {
            name,
            activate,
            grant,
            via,
        } => {
            let given =
                |on: bool, v: &Option<String>| v.clone().filter(|v| on && !v.trim().is_empty());
            let s = Settings {
                server: given(ctx.server_from_cli, &ctx.server_flag)
                    .map(|v| mcp::normalize_server(&v)),
                workspace: given(ctx.workspace_from_cli, &ctx.workspace),
                instance: given(ctx.instance_from_cli, &ctx.instance),
                via: via.filter(|v| v != auth::DEFAULT_PROFILE),
                grant,
                broker: None,
                token_store: None,
            };
            let backed = s.grant.clone();
            c.create(&name, s)?;
            if activate {
                c.activate(&name)?;
            }
            config::save(path, &c)?;
            emit(
                ctx.json,
                &json!({"created": name, "active": c.active(), "grant": backed}),
                |_| {
                    format!(
                        "Created the profile {name}{}{} in {}.",
                        match &backed {
                            Some(g) => format!(", backed by seat grant {g}"),
                            None => String::new(),
                        },
                        if activate { " and made it active" } else { "" },
                        path.display()
                    )
                },
            );
        }
        ProfilesCmd::Activate { name } => {
            c.activate(&name)?;
            config::save(path, &c)?;
            emit(ctx.json, &json!({"active": c.active()}), |_| {
                format!("The active profile is {name}.")
            });
        }
        ProfilesCmd::Delete { name } => {
            if name == auth::DEFAULT_PROFILE {
                c.delete(&name)?;
            }
            let s = c.require(&name)?;
            let mut signed_out = false;
            if s.grant.is_some() {
                signed_out = auth::held_delete_all(&server_of(&s), &name).await;
            } else if auth::store_of(Some(name.as_str())) != auth::StoreKind::Off {
                let server = server_of(&s);
                if let Ok(Some(auth::Stored::Oauth(g))) =
                    auth::keychain_get(&server, Some(name.as_str())).await
                {
                    if let Ok(http) = crate::oauth::http() {
                        crate::oauth::revoke(&http, &g).await;
                    }
                }
                signed_out = auth::keychain_delete(&server, Some(name.as_str())).await?;
            }
            c.delete(&name)?;
            config::save(path, &c)?;
            emit(
                ctx.json,
                &json!({"deleted": name, "signed_out": signed_out, "active": c.active()}),
                |_| {
                    format!(
                        "Deleted the profile {name}{}.",
                        if signed_out {
                            " and removed its sign-in from the OS keychain"
                        } else {
                            ""
                        }
                    )
                },
            );
        }
    }
    ok()
}

async fn version_cmd(ctx: &Ctx) -> Result<ExitCode> {
    let mut v = json!({"carbon": env!("CARGO_PKG_VERSION"), "mcp_api": mcp::MCP_API_VERSION});
    if ctx.server_from_cli {
        let client = ctx.client().await?;
        let (server_version, verdict) = client.version_check().await?;
        v["server"] = json!({
            "url": ctx.server(),
            "mcp_api": server_version,
            "compat": verdict,
        });
    }
    emit(ctx.json, &v, |v| {
        let mut s = format!("carbon {VERSION_LINE}\n");
        if let Some(srv) = v.get("server") {
            s.push_str(&format!(
                "server {}: Carbon MCP API {} ({})\n",
                field(srv, "url"),
                srv.get("mcp_api")
                    .and_then(Value::as_str)
                    .unwrap_or("not advertised"),
                srv["compat"]["status"].as_str().unwrap_or("?")
            ));
        }
        s
    });
    ok()
}

/// `carbon upgrade`: choose the release, download this platform's asset and
/// `SHA256SUMS`, check the one against the other, and replace the binary.
async fn upgrade_cmd(ctx: &Ctx, a: UpgradeArgs) -> Result<ExitCode> {
    use crate::release;
    let site = release::site();
    let http = release::http()?;
    let index = release::index(&http, &site).await?;
    let (chosen, server_api) = match &a.to {
        Some(want) => {
            let r = index.find(want).ok_or_else(|| {
                anyhow!(
                    "no carbon release {want} in {}; the releases are {}",
                    release::index_url(&site),
                    index
                        .releases
                        .iter()
                        .map(|r| r.version.as_str())
                        .collect::<Vec<_>>()
                        .join(", ")
                )
            })?;
            (r, None)
        }
        None => {
            let client = ctx.client().await?;
            let server = match client.version_check().await {
                Ok((v, _)) => v,
                Err(McpError::Incompatible { server, .. }) => Some(server),
                Err(e) => return Err(e.into()),
            };
            let Some(major) = server.as_deref().and_then(mcp::parse_semver).map(|v| v.0) else {
                bail!(
                    "the server {} does not advertise a Carbon MCP API version, so no release can be chosen for it; name one with --to",
                    ctx.server()
                );
            };
            let server = server.unwrap_or_default();
            let r = index.newest_speaking(major).ok_or_else(|| {
                anyhow!(
                    "no carbon release speaks Carbon MCP API {major}.x, which the server {} speaks ({server}); {} lists none",
                    ctx.server(),
                    release::index_url(&site)
                )
            })?;
            (r, Some(server))
        }
    };
    let current = env!("CARGO_PKG_VERSION");
    let target = match &a.path {
        Some(p) => p.clone(),
        None => {
            let exe = std::env::current_exe().context("cannot find the running carbon")?;
            std::fs::canonicalize(&exe).unwrap_or(exe)
        }
    };
    let mut v = json!({
        "from": current,
        "to": chosen.version,
        "api_version": chosen.api_version,
        "server_api_version": server_api,
        "path": target.display().to_string(),
        "signed": false,
    });
    if a.path.is_none() && mcp::parse_semver(&chosen.version) == mcp::parse_semver(current) {
        v["installed"] = json!(false);
        emit(ctx.json, &v, |_| {
            format!("carbon {current} is already this release; nothing to do")
        });
        return ok();
    }
    let platform = release::platform().ok_or_else(|| {
        anyhow!(
            "no release binary is published for this platform; build carbon {} from source (`cargo install --locked carbon-scm-cli --version {}`)",
            chosen.version,
            chosen.version
        )
    })?;
    let asset = release::asset_name(&chosen.version, platform);
    let base = if chosen.assets_url.ends_with('/') {
        chosen.assets_url.clone()
    } else {
        format!("{}/", chosen.assets_url)
    };
    let sums = release::get(&http, &format!("{base}SHA256SUMS")).await?;
    let sums = String::from_utf8(sums).context("SHA256SUMS is not text")?;
    let bytes = release::get(&http, &format!("{base}{asset}")).await?;
    let digest = release::check_sum(&sums, &asset, &bytes)?;
    let binary = release::extract(
        &asset,
        &bytes,
        &release::binary_in_asset(&chosen.version, platform),
    )?;
    release::replace(&target, &binary)?;
    v["installed"] = json!(true);
    v["asset"] = json!(asset);
    v["sha256"] = json!(digest);
    emit(ctx.json, &v, |v| {
        format!(
            "carbon {current} -> {} (Carbon MCP API {}) installed at {}
{} matches SHA256SUMS ({})
note: {}",
            field(v, "to"),
            v["api_version"].as_str().unwrap_or("not recorded"),
            field(v, "path"),
            field(v, "asset"),
            field(v, "sha256"),
            release::NOT_SIGNED
        )
    });
    ok()
}

async fn tools_cmd(ctx: &Ctx) -> Result<ExitCode> {
    let client = ctx.client().await?;
    let tools = client.list_tools().await?;
    let v = serde_json::to_value(tools)?;
    emit(ctx.json, &v, |_| {
        tools
            .iter()
            .map(|t| {
                let d = t
                    .description
                    .as_deref()
                    .and_then(|d| d.lines().next())
                    .unwrap_or("");
                let d: String = d.chars().take(100).collect();
                format!("{:<32} {d}", t.name)
            })
            .collect::<Vec<_>>()
            .join("\n")
    });
    ok()
}

// ------------------------------------------------------------------ api

/// The server's Carbon MCP API as a canonical catalog; refused when the
/// server marks no tool as the API (a server from before ADR-0009 D2).
async fn captured_api(client: &McpClient) -> Result<Value> {
    let captured = client.capture_catalog().await?;
    let cat = catalog::build(&captured);
    if cat["tools"].as_array().is_none_or(Vec::is_empty) {
        bail!(
            "the server marks none of its {} tools as the Carbon MCP API (`_meta[\"{}\"]` in tools/list, carbon-scm ADR-0009 D2), or the token is offered none of them",
            captured.tools.len(),
            catalog::API_META_KEY
        );
    }
    // tools/list answers what the token may see. Within one major version the
    // Carbon MCP API only adds tools, so a server of this carbon's major
    // serves every SCM tool, and one the capture lacks is one the token is
    // not offered: a catalog of what it sees would not be the API.
    let same_major = cat["api_version"]
        .as_str()
        .and_then(mcp::parse_semver)
        .zip(mcp::parse_semver(mcp::MCP_API_VERSION))
        .is_some_and(|(server, own)| server.0 == own.0);
    if same_major {
        let seen: std::collections::BTreeSet<&str> = cat["tools"]
            .as_array()
            .map(|a| a.iter().filter_map(|t| t["name"].as_str()).collect())
            .unwrap_or_default();
        let missing: Vec<&str> = catalog::SCM_TOOLS
            .iter()
            .copied()
            .filter(|n| !seen.contains(n))
            .collect();
        if !missing.is_empty() {
            bail!(
                "this token sees {} of the {} SCM tools, so the capture would not be the Carbon MCP API (tools/list answers what the token may see). Capture with a token that holds every SCM tool (the full preset). Not offered to this token: {}",
                catalog::SCM_TOOLS.len() - missing.len(),
                catalog::SCM_TOOLS.len(),
                missing.join(", ")
            );
        }
    }
    Ok(cat)
}

async fn api_cmd(ctx: &Ctx, cmd: ApiCmd) -> Result<ExitCode> {
    match cmd {
        ApiCmd::Catalog { out } => {
            let client = ctx.client().await?;
            let cat = captured_api(&client).await?;
            let text = catalog::pretty(&cat);
            match out {
                Some(path) => {
                    std::fs::write(&path, &text)
                        .with_context(|| format!("cannot write {}", path.display()))?;
                    let summary = json!({
                        "file": path.display().to_string(),
                        "api_version": cat["api_version"],
                        "server_version": cat["server"]["version"],
                        "protocol_version": cat["protocol_version"],
                        "tools": cat["tools"].as_array().map_or(0, Vec::len),
                        "catalog_sha256": cat["catalog_sha256"],
                    });
                    emit(ctx.json, &summary, output::summary);
                }
                None => print!("{text}"),
            }
            ok()
        }
        ApiCmd::Verify { file } => {
            let bytes = std::fs::read_to_string(&file)
                .with_context(|| format!("cannot read {}", file.display()))?;
            let r = catalog::check(&bytes, mcp::MCP_API_VERSION);
            let v = json!({"file": file.display().to_string(), "valid": r.failures.is_empty(), "failures": r.failures, "notes": r.notes});
            emit(ctx.json, &v, |_| {
                let mut s = String::new();
                for f in &r.failures {
                    s.push_str(&format!("FAIL {f}\n"));
                }
                for n in &r.notes {
                    s.push_str(&format!("note {n}\n"));
                }
                if r.failures.is_empty() {
                    s.push_str(&format!(
                        "ok   {} is a canonical {}\n",
                        file.display(),
                        catalog::FORMAT
                    ));
                }
                s
            });
            Ok(if r.failures.is_empty() {
                ExitCode::SUCCESS
            } else {
                ExitCode::from(EXIT_VERIFY)
            })
        }
        ApiCmd::Diff {
            from: Some(from),
            to,
            ..
        } => api_versions_diff(ctx, &from, to.as_deref().unwrap_or("server")).await,
        ApiCmd::Diff { file, .. } => {
            let file = file.ok_or_else(|| anyhow!("name a catalog file, or --from"))?;
            let bytes = std::fs::read_to_string(&file)
                .with_context(|| format!("cannot read {}", file.display()))?;
            let old: Value = serde_json::from_str(&bytes)
                .with_context(|| format!("{} is not JSON", file.display()))?;
            let client = ctx.client().await?;
            let now = captured_api(&client).await?;
            let d = catalog::diff(&old, &now);
            let v = json!({
                "file": file.display().to_string(),
                "same": d.is_empty(),
                "file_sha256": old["catalog_sha256"],
                "server_sha256": now["catalog_sha256"],
                "file_api_version": old["api_version"],
                "server_api_version": now["api_version"],
                "added": d.added, "removed": d.removed, "changed": d.changed, "other": d.other,
            });
            emit(ctx.json, &v, |_| {
                if d.is_empty() {
                    return format!("same surface: {}", field(&now, "catalog_sha256"));
                }
                let mut s = format!(
                    "{} {} -> server {}\n",
                    file.display(),
                    field(&old, "catalog_sha256"),
                    field(&now, "catalog_sha256")
                );
                for (mark, list) in [
                    ("+", &d.added),
                    ("-", &d.removed),
                    ("~", &d.changed),
                    ("~", &d.other),
                ] {
                    for n in list {
                        s.push_str(&format!("{mark} {n}\n"));
                    }
                }
                s
            });
            Ok(if d.is_empty() {
                ExitCode::SUCCESS
            } else {
                ExitCode::from(EXIT_VERIFY)
            })
        }
    }
}

/// A Carbon MCP API catalog as carbon-scm.com serves it, checked.
async fn served_catalog(http: &reqwest::Client, site: &str, version: &str) -> Result<Value> {
    let v = mcp::parse_semver(version)
        .map(|(a, b, c)| format!("{a}.{b}.{c}"))
        .ok_or_else(|| anyhow!("{version:?} is not an API version (X.Y.Z)"))?;
    let url = format!("{site}/api/carbon-mcp-api-{v}.json");
    let bytes = crate::release::get(http, &url)
        .await
        .with_context(|| format!("Carbon MCP API {v} as carbon-scm.com serves it"))?;
    let text = String::from_utf8(bytes).with_context(|| format!("{url} is not text"))?;
    let cat: Value = serde_json::from_str(&text).with_context(|| format!("{url} is not JSON"))?;
    if cat.get("format").and_then(Value::as_str) != Some(catalog::FORMAT) {
        bail!("{url} is not a {} catalog", catalog::FORMAT);
    }
    if cat.get("catalog_sha256").and_then(Value::as_str)
        != Some(catalog::surface_hash(&cat).as_str())
    {
        bail!("{url}: its catalog_sha256 does not match its surface");
    }
    Ok(cat)
}

fn change_lines(changes: &[crate::surface::Change]) -> String {
    changes.iter().map(|c| format!("{}\n", c.line())).collect()
}

fn exit_for(breaking: bool) -> Result<ExitCode> {
    Ok(if breaking {
        ExitCode::from(EXIT_VERIFY)
    } else {
        ExitCode::SUCCESS
    })
}

/// `carbon api diff --from X [--to Y|server]`.
async fn api_versions_diff(ctx: &Ctx, from: &str, to: &str) -> Result<ExitCode> {
    let site = crate::release::site();
    let http = crate::release::http()?;
    let old = served_catalog(&http, &site, from).await?;
    let new = if to == "server" {
        let client = ctx.client().await?;
        captured_api(&client).await?
    } else {
        served_catalog(&http, &site, to).await?
    };
    let changes = catalog::compare(&old, &new);
    let breaking = changes.iter().any(|c| c.breaking);
    let to_label = if to == "server" {
        format!(
            "server ({})",
            new["api_version"].as_str().unwrap_or("no version")
        )
    } else {
        to.to_string()
    };
    let v = json!({
        "from": old["api_version"],
        "to": if to == "server" { new["api_version"].clone() } else { json!(to) },
        "breaking": breaking,
        "changes": changes,
    });
    emit(ctx.json, &v, |_| {
        let verdict = match (changes.is_empty(), breaking) {
            (true, _) => "no change",
            (false, true) => "breaking",
            (false, false) => "compatible",
        };
        format!(
            "Carbon MCP API {from} -> {to_label}: {verdict}\n{}",
            change_lines(&changes)
        )
    });
    exit_for(breaking)
}

/// `carbon changes --from X [--to Y|latest]`.
async fn changes_cmd(ctx: &Ctx, a: ChangesArgs) -> Result<ExitCode> {
    use crate::release;
    let site = release::site();
    let http = release::http()?;
    let index = release::index(&http, &site).await?;
    let find = |v: &str| -> Result<&release::Release> {
        let r = if v == "latest" {
            index.latest()
        } else {
            index.find(v)
        };
        r.ok_or_else(|| {
            anyhow!(
                "no carbon release {v} in {}; the releases are {}",
                release::index_url(&site),
                index
                    .releases
                    .iter()
                    .map(|r| r.version.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            )
        })
    };
    let (from, to) = (find(&a.from)?, find(&a.to)?);
    if mcp::parse_semver(&from.version) > mcp::parse_semver(&to.version) {
        bail!(
            "--from {} is newer than --to {}; compare the older release with the newer",
            from.version,
            to.version
        );
    }
    let surface_of = |r: &release::Release| -> Option<String> {
        r.surface.as_ref().map(|p| {
            if p.starts_with("http://") || p.starts_with("https://") {
                p.clone()
            } else {
                format!("{site}{p}")
            }
        })
    };
    let mut unrecorded = Vec::new();
    let mut surfaces = Vec::new();
    for r in [from, to] {
        match surface_of(r) {
            None => unrecorded.push(r.version.clone()),
            Some(url) => {
                let bytes = release::get(&http, &url).await?;
                let v: Value =
                    serde_json::from_slice(&bytes).with_context(|| format!("{url} is not JSON"))?;
                if v.get("format").and_then(Value::as_str) != Some(crate::surface::FORMAT) {
                    bail!("{url} is not a {} file", crate::surface::FORMAT);
                }
                surfaces.push(v);
            }
        }
    }
    let surface_changes = match surfaces.as_slice() {
        [old, new] => Some(crate::surface::compare(old, new)),
        _ => None,
    };
    let api_changes = match (&from.api_version, &to.api_version) {
        (Some(x), Some(y)) if x != y => {
            let old = served_catalog(&http, &site, x).await?;
            let new = served_catalog(&http, &site, y).await?;
            Some(catalog::compare(&old, &new))
        }
        (Some(_), Some(_)) => Some(Vec::new()),
        _ => None,
    };
    let breaking = surface_changes
        .iter()
        .chain(api_changes.iter())
        .flatten()
        .any(|c| c.breaking);
    let notes: Vec<Value> = index
        .between(&from.version, &to.version)
        .iter()
        .map(|r| json!({"version": r.version, "date": r.date, "notes": r.notes}))
        .collect();
    let v = json!({
        "from": from.version,
        "to": to.version,
        "from_api_version": from.api_version,
        "to_api_version": to.api_version,
        "breaking": breaking,
        "surface": match &surface_changes {
            Some(c) => json!({"recorded": true, "changes": c}),
            None => json!({"recorded": false, "not_recorded": unrecorded}),
        },
        "api": match &api_changes {
            Some(c) => json!({"recorded": true, "changes": c}),
            None => json!({"recorded": false}),
        },
        "notes": notes,
    });
    emit(ctx.json, &v, |_| {
        let api = |o: &Option<String>| o.clone().unwrap_or_else(|| "not recorded".into());
        let mut s = format!(
            "carbon {} -> {} (Carbon MCP API {} -> {}): {}\n",
            from.version,
            to.version,
            api(&from.api_version),
            api(&to.api_version),
            if breaking { "breaking" } else { "compatible" }
        );
        match &surface_changes {
            Some(c) if c.is_empty() => s.push_str("\nCLI surface: no change\n"),
            Some(c) => s.push_str(&format!("\nCLI surface:\n{}", change_lines(c))),
            None => s.push_str(&format!(
                "\nCLI surface: not recorded for {} (released before cli-surface.json)\n",
                unrecorded.join(", ")
            )),
        }
        match &api_changes {
            Some(c) if c.is_empty() => s.push_str("\nCarbon MCP API: no change\n"),
            Some(c) => s.push_str(&format!(
                "\nCarbon MCP API {} -> {}:\n{}",
                api(&from.api_version),
                api(&to.api_version),
                change_lines(c)
            )),
            None => s.push_str("\nCarbon MCP API: not recorded\n"),
        }
        if !notes.is_empty() {
            s.push_str("\nRelease notes:\n");
            for n in &notes {
                s.push_str(&format!(
                    "\n## {} ({})\n{}\n",
                    field(n, "version"),
                    field(n, "date"),
                    field(n, "notes").trim()
                ));
            }
        }
        s
    });
    exit_for(breaking)
}

// ------------------------------------------------------------------ trees

async fn snapshot_of_cut(s: &Session, cut: &str) -> Result<String> {
    let snap = s.call("snapshots.get", json!({"cut": cut})).await?;
    snap.get("snapshot_id")
        .and_then(Value::as_str)
        .map(str::to_owned)
        .ok_or_else(|| anyhow!("snapshots.get answered no snapshot_id for cut {cut}"))
}

async fn selector(s: &Session, at: &At) -> Result<Selector> {
    Ok(if let Some(l) = &at.lane {
        Selector::Lane(l.clone())
    } else if let Some(r) = at.revision {
        Selector::Revision(r)
    } else if let Some(c) = &at.cut {
        Selector::Snapshot(snapshot_of_cut(s, c).await?)
    } else if let Some(id) = &at.snapshot {
        Selector::Snapshot(id.clone())
    } else {
        Selector::Trunk
    })
}

async fn tree_get(ctx: &Ctx, a: TreeGetArgs) -> Result<ExitCode> {
    let tree = ctx.tree(a.tree.as_deref())?;
    let s = ctx.session().await?;
    let sel = selector(&s, &a.at).await?;
    let mut offset = a.offset.unwrap_or(0);
    let mut first: Option<Value> = None;
    loop {
        let mut args = Map::new();
        args.insert("path_or_id".into(), json!(tree));
        match &sel {
            Selector::Trunk => {}
            Selector::Lane(l) => {
                args.insert("lane".into(), json!(l));
            }
            Selector::Revision(r) => {
                args.insert("revision_id".into(), json!(r));
            }
            Selector::Snapshot(id) => {
                args.insert("snapshot_id".into(), json!(id));
            }
        }
        put(
            &mut args,
            "path_prefix",
            a.prefix.as_ref().map(|p| json!(p)),
        );
        put(&mut args, "limit", a.limit.map(|l| json!(l)));
        if offset > 0 {
            args.insert("offset".into(), json!(offset));
        }
        let page = s.call("trees.get", Value::Object(args)).await?;
        let next = page.get("next_offset").and_then(Value::as_u64);
        match &mut first {
            None => first = Some(page),
            Some(f) => {
                let more = page
                    .get("entries")
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default();
                if let Some(Value::Array(list)) = f.get_mut("entries") {
                    list.extend(more);
                }
                f["next_offset"] = json!(next);
            }
        }
        match next {
            Some(n) if a.all && n > offset => offset = n,
            _ => break,
        }
    }
    let v = first.unwrap_or(Value::Null);
    emit(ctx.json, &v, |v| {
        let mut out = format!(
            "{} revision {} manifest {}\n",
            field(v, "path"),
            field(v, "revision_id"),
            field(v, "manifest_sha256")
        );
        if v.get("conflict").is_some_and(|c| !c.is_null()) {
            out.push_str(&format!("conflict:\n{}\n", output::json(&v["conflict"])));
        }
        out.push_str(&output::entries(v));
        if let Some(n) = v.get("next_offset").and_then(Value::as_u64) {
            out.push_str(&format!("(more entries: --offset {n}, or --all)\n"));
        }
        out
    });
    ok()
}

async fn tree_grep(ctx: &Ctx, a: TreeGrepArgs) -> Result<ExitCode> {
    let tree = ctx.tree(None)?;
    let s = ctx.session().await?;
    let mut args = Map::new();
    args.insert("tree".into(), json!(tree));
    put(&mut args, "q", a.pattern.as_ref().map(|q| json!(q)));
    put(&mut args, "regex", a.regex.as_ref().map(|r| json!(r)));
    match selector(&s, &a.at).await? {
        Selector::Trunk => {}
        Selector::Lane(l) => {
            args.insert("lane".into(), json!(l));
        }
        Selector::Revision(r) => {
            args.insert("revision".into(), json!(r));
        }
        Selector::Snapshot(id) => {
            args.insert("snapshot".into(), json!(id));
        }
    }
    if !a.globs.is_empty() {
        args.insert("path_glob".into(), json!(a.globs));
    }
    put(&mut args, "context_lines", a.context.map(|c| json!(c)));
    if a.case_sensitive {
        args.insert("case_sensitive".into(), json!(true));
    }
    put(&mut args, "limit", a.limit.map(|l| json!(l)));
    put(&mut args, "cursor", a.cursor.as_ref().map(|c| json!(c)));
    let v = s.call("trees.grep", Value::Object(args)).await?;
    emit(ctx.json, &v, |v| {
        let mut out = String::new();
        for h in v
            .get("hits")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            let snip = &h["snippet"];
            for b in snip
                .get("before")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
            {
                out.push_str(&format!(
                    "{}-  {}\n",
                    field(h, "path"),
                    b.as_str().unwrap_or("")
                ));
            }
            out.push_str(&format!(
                "{}:{}:{}: {}\n",
                field(h, "path"),
                field(h, "line"),
                field(h, "col"),
                snip.get("line").and_then(Value::as_str).unwrap_or("")
            ));
            for b in snip
                .get("after")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
            {
                out.push_str(&format!(
                    "{}-  {}\n",
                    field(h, "path"),
                    b.as_str().unwrap_or("")
                ));
            }
        }
        if let Some(c) = v.get("cursor").and_then(Value::as_str) {
            out.push_str(&format!("(more: --cursor {c})\n"));
        }
        out
    });
    ok()
}

async fn materialize_cmd(ctx: &Ctx, a: MaterializeArgs) -> Result<ExitCode> {
    let tree = ctx.tree(None)?;
    let s = ctx.session().await?;
    let sel = selector(&s, &a.at).await?;
    let mut req = materialize::Request::new(tree, sel);
    req.path_prefix = a.path_prefix;
    req.surface = a.surface;
    req.perspective = a.perspective;
    req.through = a.through;
    req.recurse = a.recurse;
    req.depth = a.depth;
    let opts = materialize::Options {
        replace: a.replace,
        read_only: a.read_only,
        concurrency: a.jobs,
        marker: !a.no_marker,
    };
    let report = materialize::materialize(&s, &req, &a.dir, &opts).await?;
    let v = serde_json::to_value(&report)?;
    emit(ctx.json, &v, |_| {
        let mut out = format!(
            "materialized {} files ({} executable, {} symlinks, {} bytes) into {}\nmanifest {} {}\n",
            report.files,
            report.executables,
            report.symlinks,
            report.bytes,
            report.dir,
            report.manifest_sha256,
            if report.manifest_verified {
                "verified"
            } else {
                "not recomputed (partial)"
            }
        );
        for s in &report.skipped {
            out.push_str(&format!("skipped: {s}\n"));
        }
        for n in &report.notes {
            out.push_str(&format!("note: {n}\n"));
        }
        if let Some(m) = &report.marker {
            out.push_str(&format!("marker {m}\n"));
        }
        out
    });
    ok()
}

async fn blob_cmd(ctx: &Ctx, cmd: BlobCmd) -> Result<ExitCode> {
    let BlobCmd::Get {
        sha256,
        output: out,
    } = cmd;
    let s = ctx.session().await?;
    let bytes = materialize::read_blob(&s, &sha256).await?;
    match out {
        Some(path) => {
            std::fs::write(&path, &bytes)
                .with_context(|| format!("cannot write {}", path.display()))?;
            let v = json!({"sha256": sha256.to_ascii_lowercase(), "size": bytes.len(), "written_to": path.display().to_string()});
            emit(ctx.json, &v, |_| {
                format!(
                    "{} bytes verified and written to {}",
                    bytes.len(),
                    path.display()
                )
            });
        }
        None if ctx.json => {
            let v = json!({
                "sha256": sha256.to_ascii_lowercase(),
                "size": bytes.len(),
                "content_base64": base64::engine::general_purpose::STANDARD.encode(&bytes),
            });
            println!("{}", output::json(&v));
        }
        None => {
            let mut stdout = std::io::stdout().lock();
            stdout.write_all(&bytes)?;
            stdout.flush()?;
        }
    }
    ok()
}

// ------------------------------------------------------------------ patch

async fn put_blob(s: &Session, bytes: &[u8]) -> Result<String> {
    let sha = crate::seal::sha256_hex(bytes);
    let v = s
        .call(
            "blobs.put",
            json!({
                "content_base64": base64::engine::general_purpose::STANDARD.encode(bytes),
                "sha256": sha,
            }),
        )
        .await?;
    v.get("sha256")
        .and_then(Value::as_str)
        .map(str::to_owned)
        .ok_or_else(|| anyhow!("blobs.put answered no sha256"))
}

/// A patch prepared for `trees.apply_patch`: the arguments, and what to
/// record in the materialize markers once the server accepts it.
pub struct PreparedPatch {
    pub args: Map<String, Value>,
    /// Each marker an operation's expected hash came from, by its root.
    pub markers: BTreeMap<PathBuf, marker::Marker>,
    /// Per operation (by index), the marker root it records into.
    pub records: Vec<Option<PathBuf>>,
}

/// `<path>=<sha256|absent>`.
pub fn parse_expect(spec: &str) -> Result<(String, Option<String>)> {
    let (path, v) = spec
        .split_once('=')
        .ok_or_else(|| anyhow!("--expect takes <path>=<sha256|absent>, not `{spec}`"))?;
    if path.is_empty() {
        bail!("--expect takes <path>=<sha256|absent>, not `{spec}`");
    }
    if v == "absent" {
        return Ok((path.to_string(), None));
    }
    if v.len() != 64 || !v.bytes().all(|b| b.is_ascii_hexdigit()) {
        bail!("--expect {path}: `{v}` is not a SHA-256 (64 hex characters) or `absent`");
    }
    Ok((path.to_string(), Some(v.to_ascii_lowercase())))
}

/// The whole-entry path an operation replaces, removes or moves (ADR-0006 D1).
fn whole_entry_path(op: &Value) -> Option<&str> {
    match op.get("op").and_then(Value::as_str) {
        Some("upsert" | "remove" | "move") => op.get("entry_path").and_then(Value::as_str),
        _ => None,
    }
}

/// The `trees.apply_patch` arguments for a patch command line, before
/// `workspace` is added. Binary upserts are stored with `blobs.put` first.
pub async fn patch_arguments(
    s: &Session,
    tree: &str,
    a: &PatchArgs,
    m: &ArgMatches,
) -> Result<Map<String, Value>> {
    Ok(prepare_patch(s, tree, a, m).await?.args)
}

/// [`patch_arguments`], with the stale-copy guard (ADR-0006 D3): each
/// whole-entry operation names, in `expected_entries`, what the materialize
/// marker (or `--expect`) says the entry held when it was read.
pub async fn prepare_patch(
    s: &Session,
    tree: &str,
    a: &PatchArgs,
    m: &ArgMatches,
) -> Result<PreparedPatch> {
    let cwd = std::env::current_dir().ok();
    let cwd_marker = cwd
        .as_deref()
        .and_then(marker::find)
        .filter(|(_, mk)| mk.describes(s.workspace(), tree));
    let mut markers: BTreeMap<PathBuf, marker::Marker> = BTreeMap::new();
    let mut records: Vec<Option<PathBuf>> = Vec::new();
    let mut use_marker = |found: Option<(PathBuf, marker::Marker)>| -> Option<PathBuf> {
        let (root, mk) = found?;
        markers.entry(root.clone()).or_insert(mk);
        Some(root)
    };
    let operations: Vec<Value> = if let Some(file) = &a.ops {
        let text =
            String::from_utf8(read_input(file)?).context("the operations file is not UTF-8")?;
        let ops = patch::ops_from_json(&text)?;
        for _ in &ops {
            records.push(use_marker(cwd_marker.clone()));
        }
        ops
    } else {
        let planned = patch::ops_from_matches(m)?;
        if planned.is_empty() {
            bail!("no operation: pass --upsert, --remove, --move, --replace, --submodule or --ops");
        }
        let mut out = Vec::with_capacity(planned.len());
        for op in &planned {
            if let patch::PlannedOp::Upsert { file, .. } = op {
                let content = patch::read_content(file)?;
                let blob = match &content {
                    Content::Binary(bytes) => Some(put_blob(s, bytes).await?),
                    Content::Text(_) => None,
                };
                out.push(patch::op_json(op, Some(&content), blob.as_deref()));
                let near = marker::find(file).filter(|(_, mk)| mk.describes(s.workspace(), tree));
                records.push(use_marker(near.or_else(|| cwd_marker.clone())));
            } else {
                out.push(patch::op_json(op, None, None));
                records.push(use_marker(cwd_marker.clone()));
            }
        }
        out
    };
    if operations.len() > 200 {
        bail!(
            "{} operations; one patch carries at most 200",
            operations.len()
        );
    }
    for op in &operations {
        for key in ["entry_path", "to_path"] {
            if let Some(p) = op.get(key).and_then(Value::as_str) {
                if marker::is_marker_path(p) {
                    bail!("{p} is the materialize marker; it is never uploaded");
                }
            }
        }
    }

    // What each whole entry held when it was read (ADR-0006 D3, Carbon
    // Forge ADR-0235 D1): --expect, else --base, else the marker. A whole
    // entry none of them covers is refused here: the server never supplies
    // a base on the writer's behalf, and neither does this CLI.
    let mut explicit = BTreeMap::new();
    for spec in &a.expect {
        let (p, h) = parse_expect(spec)?;
        explicit.insert(p, h);
    }
    let whole: Vec<String> = operations
        .iter()
        .filter_map(whole_entry_path)
        .filter(|p| !explicit.contains_key(*p))
        .map(str::to_owned)
        .collect();
    let at_base = match a.base {
        Some(revision) => entries_at_revision(s, tree, revision, &whole).await?,
        None => BTreeMap::new(),
    };
    let mut expected: BTreeMap<String, Option<String>> = BTreeMap::new();
    let mut unchecked = Vec::new();
    for (i, op) in operations.iter().enumerate() {
        let Some(p) = whole_entry_path(op) else {
            continue;
        };
        if explicit.contains_key(p) {
            continue;
        }
        if let Some(h) = at_base.get(p) {
            expected.entry(p.to_string()).or_insert(h.clone());
            continue;
        }
        let said = records[i]
            .as_ref()
            .and_then(|root| markers.get(root))
            .map(|mk| mk.expected(p));
        match said {
            Some(marker::Expected::Hash(h)) => {
                expected.entry(p.to_string()).or_insert(Some(h));
            }
            Some(marker::Expected::Absent | marker::Expected::Link) => {
                expected.entry(p.to_string()).or_insert(None);
            }
            _ => unchecked.push(p.to_string()),
        }
    }
    expected.extend(explicit);
    unchecked.retain(|p| !expected.contains_key(p));
    unchecked.sort();
    unchecked.dedup();
    if !unchecked.is_empty() {
        bail!(
            "no base for {}: a patch names what each entry it replaces, removes or moves held when you read it. Edit a copy from `carbon materialize` (without --no-marker), or pass --base <revision> with the trunk revision you read, or --expect PATH=SHA256|absent",
            unchecked.join(", ")
        );
    }

    let mut args = Map::new();
    args.insert("path".into(), json!(tree));
    args.insert("lane".into(), json!(a.lane));
    args.insert("intent".into(), json!(a.intent));
    args.insert("operations".into(), Value::Array(operations));
    if a.dry_run {
        args.insert("dry_run".into(), json!(true));
    }
    put(
        &mut args,
        "expected_revision_id",
        a.expected_revision.map(|r| json!(r)),
    );
    if !expected.is_empty() {
        let map: Map<String, Value> = expected
            .into_iter()
            .map(|(p, h)| (p, h.map_or(Value::Null, Value::String)))
            .collect();
        args.insert("expected_entries".into(), Value::Object(map));
    }
    put(
        &mut args,
        "idempotency_key",
        a.idempotency_key.as_ref().map(|k| json!(k)),
    );
    Ok(PreparedPatch {
        args,
        markers,
        records,
    })
}

/// True when the server's `tools/list` schema for `tool` names `arg`.
async fn server_takes(s: &Session, tool: &str, arg: &str) -> bool {
    let Ok(tools) = s.client.list_tools().await else {
        return false;
    };
    let alt = tool.replace('.', "_");
    tools
        .iter()
        .find(|t| t.name == tool || t.name == alt)
        .and_then(|t| t.input_schema.as_ref())
        .and_then(|sch| sch.get("properties"))
        .is_some_and(|props| props.get(arg).is_some())
}

/// What the trunk held at `revision` for each of `paths`: its SHA-256, or
/// None when it was absent or a submodule link (`expected_entries` names
/// both as null). One `trees.get` per path, filtered to the exact path.
async fn entries_at_revision(
    s: &Session,
    tree: &str,
    revision: u64,
    paths: &[String],
) -> Result<BTreeMap<String, Option<String>>> {
    let mut out = BTreeMap::new();
    for p in paths {
        if out.contains_key(p) {
            continue;
        }
        let mut held = None;
        let mut offset = 0u64;
        loop {
            let mut args = Map::new();
            args.insert("path_or_id".into(), json!(tree));
            args.insert("revision_id".into(), json!(revision));
            args.insert("path_prefix".into(), json!(p));
            args.insert("limit".into(), json!(1000));
            if offset > 0 {
                args.insert("offset".into(), json!(offset));
            }
            let page = s
                .call("trees.get", Value::Object(args))
                .await
                .with_context(|| format!("--base {revision}: reading {p} at that revision"))?;
            let found = page
                .get("entries")
                .and_then(Value::as_array)
                .and_then(|list| {
                    list.iter()
                        .find(|e| e.get("path").and_then(Value::as_str) == Some(p.as_str()))
                        .cloned()
                });
            if let Some(e) = found {
                if e.get("mode").and_then(Value::as_str) != Some("160000") {
                    held = e
                        .get("sha256")
                        .and_then(Value::as_str)
                        .map(str::to_ascii_lowercase);
                }
                break;
            }
            match page.get("next_offset").and_then(Value::as_u64) {
                Some(n) if n > offset => offset = n,
                _ => break,
            }
        }
        out.insert(p.clone(), held);
    }
    Ok(out)
}

/// Record in the markers what an accepted patch wrote, so the next upload
/// from the same copy names it (ADR-0006 D3).
fn record_patch(p: &mut PreparedPatch, reply: &Value) -> Result<()> {
    let ops = p
        .args
        .get("operations")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let results = reply
        .get("results")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let mut touched = std::collections::BTreeSet::new();
    for (i, op) in ops.iter().enumerate() {
        let Some(root) = p.records.get(i).cloned().flatten() else {
            continue;
        };
        let Some(mk) = p.markers.get_mut(&root) else {
            continue;
        };
        let entry = op.get("entry_path").and_then(Value::as_str).unwrap_or("");
        let sha = results
            .iter()
            .find(|r| r.get("index").and_then(Value::as_u64) == Some(i as u64))
            .and_then(|r| r.get("sha256"))
            .and_then(Value::as_str);
        let link = op.get("mode").and_then(Value::as_str) == Some("160000");
        match op.get("op").and_then(Value::as_str) {
            Some("upsert") if link => mk.record_submodule(
                entry,
                op.get("commit").and_then(Value::as_str),
                op.get("ref").and_then(Value::as_str),
            ),
            Some("upsert" | "patch") => match sha {
                Some(h) => mk.record(entry, Some(h)),
                None => continue,
            },
            Some("remove") => mk.record(entry, None),
            Some("move") => {
                let to = op.get("to_path").and_then(Value::as_str).unwrap_or("");
                mk.record_move(entry, to);
            }
            _ => continue,
        }
        touched.insert(root);
    }
    for root in touched {
        marker::write(&root, &p.markers[&root])?;
    }
    Ok(())
}

async fn patch_cmd(ctx: &Ctx, a: PatchArgs, m: &ArgMatches) -> Result<ExitCode> {
    let tree = ctx.tree(None)?;
    let s = ctx.session().await?;
    let mut prepared = prepare_patch(&s, &tree, &a, m).await?;
    let v = match s
        .call("trees.apply_patch", Value::Object(prepared.args.clone()))
        .await
    {
        Ok(v) => v,
        Err(e) => {
            if e.to_string().contains("since you read") {
                eprintln!(
                    "carbon: `carbon lane review {}` shows what changed under the lane; materialize again and redo the change from what it holds now.",
                    a.lane
                );
            }
            return Err(e.into());
        }
    };
    if !a.dry_run {
        if let Err(e) = record_patch(&mut prepared, &v) {
            eprintln!(
                "carbon: the patch was stored, but the materialize marker was not updated: {e:#}"
            );
        }
    }
    // carbon-scm ADR-0012 D3: the write's path rule conflicts, at the write.
    emit(ctx.json, &v, crate::rules::summary);
    ok()
}

// ------------------------------------------------------------------ lanes

async fn lane_cmd(ctx: &Ctx, cmd: LaneCmd) -> Result<ExitCode> {
    let s = ctx.session().await?;
    let (tool, args) = match cmd {
        LaneCmd::List {
            status,
            actor,
            execution,
        } => {
            let mut a = Map::new();
            put(&mut a, "status", status.map(|x| json!(x)));
            put(&mut a, "actor", actor.map(|x| json!(x)));
            put(&mut a, "execution", execution.map(|x| json!(x)));
            let v = s.call("lanes.list", Value::Object(a)).await?;
            emit(ctx.json, &v, lane_table);
            return ok();
        }
        LaneCmd::Create { label, owner } => {
            let mut a = Map::new();
            a.insert("label".into(), json!(label));
            put(&mut a, "owner", owner.map(|o| json!(o)));
            ("lanes.create", a)
        }
        LaneCmd::Get { label, id, status } => {
            let mut a = Map::new();
            put(&mut a, "label", label.map(|l| json!(l)));
            put(&mut a, "lane_id", id.map(|i| json!(i)));
            put(&mut a, "status", status.map(|st| json!(st)));
            ("lanes.get", a)
        }
        LaneCmd::Diff {
            label,
            limit,
            offset,
        } => {
            let mut a = Map::new();
            a.insert("label".into(), json!(label));
            put(&mut a, "limit", limit.map(|l| json!(l)));
            put(&mut a, "offset", offset.map(|o| json!(o)));
            ("lanes.diff", a)
        }
        LaneCmd::Conflicts {
            label,
            limit,
            offset,
        } => {
            let mut a = Map::new();
            a.insert("label".into(), json!(label));
            put(&mut a, "limit", limit.map(|l| json!(l)));
            put(&mut a, "offset", offset.map(|o| json!(o)));
            ("lanes.conflicts", a)
        }
        LaneCmd::Review {
            label,
            no_diff,
            limit,
            offset,
        } => {
            if !server_takes(&s, "lanes.conflicts", "include_moved").await {
                bail!(
                    "this server does not present what moved under a lane (lanes.conflicts takes no include_moved); `carbon lane conflicts {label}` shows its conflicts"
                );
            }
            let mut a = Map::new();
            a.insert("label".into(), json!(label));
            a.insert("include_moved".into(), json!(true));
            put(&mut a, "limit", limit.map(|l| json!(l)));
            put(&mut a, "offset", offset.map(|o| json!(o)));
            let v = s.call("lanes.conflicts", Value::Object(a)).await?;
            emit(ctx.json, &v, |v| review::render(v, !no_diff));
            return Ok(if review::has_conflict(&v) {
                ExitCode::from(EXIT_ERROR)
            } else {
                ExitCode::SUCCESS
            });
        }
        LaneCmd::Resolve {
            patch_id,
            computed_against,
            note,
            replace,
            old,
            new,
            upsert,
            mode,
            remove,
            drop,
            idempotency_key,
        } => {
            let mut a = Map::new();
            a.insert("patch_id".into(), json!(patch_id));
            let against = match computed_against.as_str() {
                "none" => Value::Null,
                r => json!(r.parse::<u64>().map_err(|_| anyhow!(
                    "--computed-against takes a trunk revision or `none`, not `{r}`"
                ))?),
            };
            a.insert("computed_against".into(), against);
            a.insert("note".into(), json!(note));
            if old.len() != replace.len() || new.len() != replace.len() {
                bail!("each --replace takes one --old and one --new");
            }
            let patches: Vec<Value> = replace
                .iter()
                .zip(&old)
                .zip(&new)
                .map(|((p, o), n)| json!({"entry_path": p, "old_string": o, "new_string": n}))
                .collect();
            let mut modes = BTreeMap::new();
            for spec in &mode {
                let (p, m) = patch::parse_mode(spec)?;
                modes.insert(p, m);
            }
            let mut upserts = Vec::with_capacity(upsert.len());
            for spec in &upsert {
                let (p, file) = patch::parse_upsert(spec)?;
                if marker::is_marker_path(&p) {
                    bail!("{p} is the materialize marker; it is never uploaded");
                }
                let bytes = match patch::read_content(&file)? {
                    Content::Text(t) => t.into_bytes(),
                    Content::Binary(b) => b,
                };
                let mut u = json!({"path": p, "sha256": put_blob(&s, &bytes).await?});
                if let Some(m) = modes.remove(&p) {
                    u["mode"] = json!(m);
                }
                upserts.push(u);
            }
            if let Some(p) = modes.keys().next() {
                bail!("--mode {p}: no --upsert writes it");
            }
            if patches.is_empty() && upserts.is_empty() && remove.is_empty() && drop.is_empty() {
                bail!("the resolution names nothing: pass --replace, --upsert, --remove or --drop");
            }
            for (key, v) in [
                ("patches", patches),
                ("upserts", upserts),
                ("removals", remove.into_iter().map(Value::String).collect()),
                (
                    "drop_entries",
                    drop.into_iter().map(Value::String).collect(),
                ),
            ] {
                if !v.is_empty() {
                    a.insert(key.into(), Value::Array(v));
                }
            }
            put(&mut a, "idempotency_key", idempotency_key.map(|k| json!(k)));
            ("lanes.resolve", a)
        }
        LaneCmd::Approve {
            label,
            failure,
            composition_hash,
            note,
        } => {
            let mut a = Map::new();
            a.insert("lane".into(), json!(label));
            if failure {
                a.insert("conclusion".into(), json!("failure"));
            }
            put(
                &mut a,
                "composition_hash",
                composition_hash.map(|h| json!(h)),
            );
            put(&mut a, "note", note.map(|n| json!(n)));
            ("lanes.approve", a)
        }
        LaneCmd::Land {
            label,
            intent,
            dry_run,
            override_rows,
            override_reason,
            expect,
            no_expect,
            idempotency_key,
        } => {
            if let Ok(lane) = s.call("lanes.get", json!({"label": label})).await {
                let moved = lane.get("moved_count").and_then(Value::as_u64).unwrap_or(0);
                if moved > 0 {
                    eprintln!(
                        "carbon: the trunk moved under {moved} patch{} of lane {label} since {} taken; `carbon lane review {label}` shows what changed.",
                        if moved == 1 { "" } else { "es" },
                        if moved == 1 { "it was" } else { "they were" }
                    );
                }
            }
            let mut a = Map::new();
            a.insert("label".into(), json!(label));
            a.insert("intent".into(), json!(intent));
            if dry_run {
                a.insert("dry_run".into(), json!(true));
            }
            if let Some(reason) = override_reason {
                a.insert(
                    "override".into(),
                    json!({"rows": override_rows_arg(&override_rows), "reason": reason}),
                );
            }
            // carbon-scm ADR-0006 D8: land the composition that was tested.
            let copy = crate::marker::find(std::path::Path::new("."))
                .map(|(_, m)| m)
                .filter(|m| {
                    m.lane.as_deref() == Some(label.as_str()) && m.workspace == s.workspace()
                });
            let expected = if no_expect {
                eprintln!(
                    "carbon: --no-expect: the landing is not checked against the composition you tested."
                );
                None
            } else if let Some(h) = expect {
                Some(h)
            } else if let Some(h) = copy.as_ref().and_then(|m| m.composition_hash.clone()) {
                Some(h)
            } else {
                eprintln!(
                    "carbon: no materialized copy of lane {label} here records its composition; the landing is not checked against what you tested (materialize the lane, test it and land from there, or pass --expect)."
                );
                None
            };
            let expected = match expected {
                Some(h) if server_takes(&s, "lanes.land", "expected_composition_hash").await => {
                    Some(h)
                }
                Some(h) => {
                    eprintln!(
                        "carbon: the server does not take expected_composition_hash (Carbon MCP API 3.4.0); the landing is not checked against composition {h}."
                    );
                    None
                }
                None => None,
            };
            put(
                &mut a,
                "expected_composition_hash",
                expected.map(|h| json!(h)),
            );
            put(&mut a, "idempotency_key", idempotency_key.map(|k| json!(k)));
            let v = s.call("lanes.land", Value::Object(a)).await?;
            emit(ctx.json, &v, crate::rules::summary);
            if !dry_run {
                landed_against_tested(&v, copy.as_ref());
            }
            return ok();
        }
        LaneCmd::Abandon { label, reason } => {
            let mut a = Map::new();
            a.insert("label".into(), json!(label));
            a.insert("reason".into(), json!(reason));
            ("lanes.abandon", a)
        }
    };
    let v = s.call(tool, Value::Object(args)).await?;
    // carbon-scm ADR-0012 D3: lanes.get, lanes.conflicts and a landing's dry
    // run show path rule conflicts beside the conflicts.
    emit(ctx.json, &v, crate::rules::summary);
    ok()
}

/// carbon-scm ADR-0006 D8: each tree a landing wrote, its manifest against
/// the one the lane's copy was tested at, on standard error.
fn landed_against_tested(v: &Value, copy: Option<&crate::marker::Marker>) {
    let Some(written) = v.get("substrate").and_then(Value::as_array) else {
        return;
    };
    for t in written {
        let (Some(path), Some(landed)) = (
            t.get("path").and_then(Value::as_str),
            t.get("manifest_sha256").and_then(Value::as_str),
        ) else {
            continue;
        };
        let tested = copy
            .filter(|m| m.tree.as_deref() == Some(path))
            .and_then(|m| m.manifest_sha256.as_deref());
        match tested {
            Some(t) if t == landed => {
                eprintln!("carbon: {path}: landed manifest {landed}, the one tested.")
            }
            Some(t) => eprintln!(
                "carbon: {path}: landed manifest {landed}, not the {t} tested; the landing stands, so test what landed."
            ),
            None => eprintln!("carbon: {path}: landed manifest {landed}."),
        }
    }
}

/// `--override` rows as lanes.land takes them: a .landing-rules line as a
/// number, anything else (trunk_clearance, fork_clearance, all) as named.
fn override_rows_arg(rows: &[String]) -> Value {
    Value::Array(
        rows.iter()
            .map(|r| match r.parse::<u64>() {
                Ok(n) => json!(n),
                Err(_) => json!(r),
            })
            .collect(),
    )
}

/// `lane list` as a table: status, patches, label, created.
fn lane_table(v: &Value) -> String {
    let Some(lanes) = v.get("lanes").and_then(Value::as_array) else {
        return output::summary(v);
    };
    if lanes.is_empty() {
        return "(no lanes)".to_string();
    }
    let mut out = String::new();
    for l in lanes {
        let f = |k: &str| l.get(k).and_then(Value::as_str).unwrap_or("-").to_string();
        let patches = l.get("patch_count").and_then(Value::as_u64).unwrap_or(0);
        let created = f("created_at");
        out.push_str(&format!(
            "{:<9} {:>3} patch{}  {:<40} {}\n",
            f("status"),
            patches,
            if patches == 1 { " " } else { "es" },
            f("label"),
            created.get(..16).unwrap_or(&created)
        ));
    }
    out.trim_end().to_string()
}

// ------------------------------------------------------------------ exec

/// A child process with the environment `carbon exec` gives (ADR-0008 D4,
/// ADR-0009 D6): CARBON_TOKEN (a token, or a fresh OAuth access token), which
/// reaches only the child and is never printed; CARBON_SERVER; CARBON_PROFILE
/// (carbon-scm ADR-0011 D6); CARBON_WORKSPACE, CARBON_INSTANCE and
/// CARBON_TREE when set. A grant-backed profile hands its exchanged token
/// and no CARBON_PROFILE, so a carbon run there acts with that token as it
/// is (carbon-scm spec R13.19).
async fn child_with_carbon_env(
    ctx: &Ctx,
    program: &std::ffi::OsStr,
) -> Result<std::process::Command> {
    let server = ctx.server();
    if ctx.settings.broker.is_some() {
        bail!(
            "The profile `{}` is a spawned child's: its token stays with its broker and is never handed to a command's environment. Run the command directly; `carbon` there acts as the child.",
            ctx.profile
        );
    }
    if let Some(grant) = ctx.settings.grant.as_deref() {
        let (_, held) = ctx.grant_client(&server, grant).await?;
        let token = held.token;
        let mut cmd = std::process::Command::new(program);
        cmd.env(auth::TOKEN_ENV, token.expose())
            .env("CARBON_SERVER", &server)
            .env_remove(auth::PROFILE_ENV);
        carbon_scope_env(ctx, &mut cmd);
        if ctx.debug {
            eprintln!(
                "# run {} with the token exchanged under seat grant {grant}",
                program.to_string_lossy()
            );
        }
        return Ok(cmd);
    }
    let resolved = auth::resolve(&server, ctx.profile(), ctx.token_stdin).await?;
    let source = resolved.source;
    let Some(token) = resolved.for_request(&server)? else {
        bail!(
            "no token for {server}: run `carbon auth login`, set CARBON_TOKEN, or pass --token-stdin"
        );
    };
    let mut cmd = std::process::Command::new(program);
    cmd.env(auth::TOKEN_ENV, token.expose())
        .env("CARBON_SERVER", &server)
        .env(auth::PROFILE_ENV, &ctx.profile);
    carbon_scope_env(ctx, &mut cmd);
    if ctx.debug {
        eprintln!(
            "# run {} with the token from {}",
            program.to_string_lossy(),
            source
        );
    }
    Ok(cmd)
}

/// CARBON_WORKSPACE, CARBON_INSTANCE and CARBON_TREE, when set.
fn carbon_scope_env(ctx: &Ctx, cmd: &mut std::process::Command) {
    if let Ok(ws) = ctx.workspace() {
        cmd.env("CARBON_WORKSPACE", ws);
    }
    if let Some(i) = ctx.instance() {
        cmd.env("CARBON_INSTANCE", i);
    }
    if let Some(t) = &ctx.tree {
        cmd.env("CARBON_TREE", t);
    }
}

// ------------------------------------------------------------ seat grants

/// `carbon grant request` (Carbon Forge ADR-0230 D4): propose a seat grant
/// with the via profile's credential, wait for the person to decide it, and
/// on acceptance make the grant-backed profile. Nothing it prints is secret:
/// the proposal, the grant's id and the profile's name.
async fn grant_request_cmd(ctx: &Ctx, a: GrantRequestArgs, name: String) -> Result<ExitCode> {
    if ctx.settings.grant.is_some() {
        bail!(
            "The profile `{}` is itself backed by a grant; ask for a grant with a profile that signs in on its own (--via).",
            ctx.profile
        );
    }
    auth::check_profile(&name).map_err(|e| {
        anyhow!("{e}; the seat's label is not a profile name, so name the new profile with --profile <name>")
    })?;
    let path = ctx.config_path()?;
    if ctx.config.exists(&name) {
        bail!("the profile `{name}` already exists; name another with --profile <name>");
    }
    let s = ctx.session().await?;
    let key = match a.proposal.clone() {
        Some(k) => k,
        None => {
            let mut act = json!({
                "tools": {"preset": a.tools},
                "role_cap": if a.read_only { "viewer" } else { "inherit" },
            });
            if !a.reach.is_empty() {
                act["workspace_ids"] = json!(a.reach);
            }
            if let Some(d) = a.days {
                act["days"] = json!(d);
            }
            let source = a.source.clone().unwrap_or_else(|| {
                format!(
                    "carbon grant request, for the profile `{name}` exchanging with `{}`",
                    ctx.profile
                )
            });
            let v = s
                .call(
                    "proposals.create",
                    json!({"kind": "seat_grant.create", "target": a.seat, "act": act, "source": source}),
                )
                .await?;
            v["proposal"]["key"]
                .as_str()
                .ok_or_else(|| anyhow!("proposals.create answered no proposal key"))?
                .to_string()
        }
    };
    let resume = format!(
        "carbon grant request --seat {} --profile {name} --proposal {key}",
        a.seat
    );
    if !ctx.json {
        eprintln!("Proposed {key}; waiting for its acceptance under Waiting for you.");
    }
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(a.wait);
    let proposal = loop {
        let v = s.call("proposals.get", json!({"proposal": key})).await?;
        let p = v["proposal"].clone();
        if p["status"].as_str() != Some("waiting") {
            break p;
        }
        if std::time::Instant::now() >= deadline {
            bail!("{key} still waits for its decision; run `{resume}` to keep waiting.");
        }
        tokio::time::sleep(std::time::Duration::from_secs(a.interval)).await;
    };
    let status = proposal["status"].as_str().unwrap_or("");
    if status != "accepted" {
        bail!(
            "{key} was {status}, so no profile was made; `carbon call proposals.history` shows why."
        );
    }
    let grant = proposal["result"]["grant"]
        .as_str()
        .filter(|g| config::is_grant_id(g))
        .ok_or_else(|| anyhow!("{key} was accepted, but its result names no seat grant"))?
        .to_string();
    let mut c = ctx.config.clone();
    c.create(
        &name,
        Settings {
            server: Some(ctx.server()),
            workspace: Some(s.workspace().to_string()),
            instance: ctx.instance(),
            grant: Some(grant.clone()),
            via: Some(ctx.profile.clone()).filter(|v| v != auth::DEFAULT_PROFILE),
            broker: None,
            token_store: None,
        },
    )?;
    config::save(&path, &c)?;
    emit(
        ctx.json,
        &json!({"proposal": key, "grant": grant, "created": name, "via": ctx.profile}),
        |_| {
            format!(
                "{key} was accepted: seat grant {grant}. Created the profile {name}, backed by it and exchanging with the credential of `{}`, in {}.",
                ctx.profile,
                path.display()
            )
        },
    );
    ok()
}

/// Exchange the person's credential for a token under the profile's seat
/// grant (`tokens.exchange`; Carbon Forge ADR-0227 D2, D5). The credential is
/// found in R13.8's order with the via profile's store entry last. The
/// exchange is never traced, since its answer holds the token; a refusal is
/// never answered by acting with the person's credential.
async fn exchange(ctx: &Ctx, server: &str, grant: &str) -> Result<auth::Held> {
    let via = ctx.settings.via();
    let person = auth::resolve(server, Some(via), ctx.token_stdin).await?;
    let source = person.source;
    let Some(token) = person.for_request(server)? else {
        bail!(
            "The profile `{}` cannot act: its via profile `{via}` is not signed in to {server}; run `carbon --profile {via} auth login`.",
            ctx.profile
        );
    };
    if ctx.debug {
        eprintln!(
            "# server {server}; exchanging under seat grant {grant} with the credential from {}",
            source
        );
    }
    let client = McpClient::new(ClientOptions {
        endpoint: server.to_string(),
        token: Some(token),
        debug: false,
        ignore_version: ctx.ignore_version,
    })?;
    let label = auth::session_label(&ctx.profile, ctx.session.as_deref());
    let v = client
        .call_tool(
            "tokens.exchange",
            Value::Object(exchange_arguments(grant, &label, |name| {
                std::env::var(name).ok()
            })),
        )
        .await
        .map_err(|e| exchange_refusal(&ctx.profile, grant, &label, server, e))?;
    let access = v
        .get("access_token")
        .and_then(Value::as_str)
        .ok_or_else(|| anyhow!("tokens.exchange answered no access_token"))?;
    let expires_in = v
        .get("expires_in")
        .and_then(Value::as_i64)
        .ok_or_else(|| anyhow!("tokens.exchange answered no expires_in"))?;
    // zaru ITEM-1064: a seat grant's token acts only seated. An exchange
    // that opened or resumed no session on the grant's seat is refused, and
    // its token is not kept.
    let Some(session) = v
        .get("session")
        .and_then(|s| s.get("id"))
        .and_then(Value::as_str)
        .filter(|id| !id.is_empty())
    else {
        bail!(
            "The profile `{}` cannot act: the exchange under seat grant {grant} opened no session on its seat, and nothing runs unseated. Check the seat's sessions (`seats.sessions`) and its session cap, then try again.",
            ctx.profile
        );
    };
    let seat = v
        .get("grant")
        .and_then(|g| g.get("seat"))
        .and_then(Value::as_str)
        .map(str::to_string);
    let held = auth::Held {
        token: auth::Token::new(access)?,
        expires_at: crate::oauth::now() + expires_in,
        grant: grant.to_string(),
        seat,
        session: Some(session.to_string()),
    };
    auth::held_set(server, &ctx.profile, ctx.session.as_deref(), &held).await;
    Ok(held)
}

/// The client a session this carbon opens records: `carbon <version>`.
fn client_name() -> String {
    format!("carbon {}", env!("CARGO_PKG_VERSION"))
}

/// The environment variable naming the harness a grant-backed session runs in.
pub const HARNESS_ENV: &str = "CARBON_HARNESS";
/// The environment variable naming the model a grant-backed session runs.
pub const MODEL_ENV: &str = "CARBON_MODEL";

/// `tokens.exchange`'s arguments (spec R8.11, R13.16): the grant, the
/// session label (the profile's name, or `<profile>/<session>` for a named
/// session, zaru ITEM-1065), the client always, and the harness
/// and model from CARBON_HARNESS and CARBON_MODEL when they hold a value
/// (carbon-scm ITEM-3), so the session says what runs it.
fn exchange_arguments(
    grant: &str,
    label: &str,
    env: impl Fn(&str) -> Option<String>,
) -> Map<String, Value> {
    let mut args = Map::new();
    args.insert("grant".into(), json!(grant));
    args.insert("session_label".into(), json!(label));
    args.insert("client".into(), json!(client_name()));
    for (key, var) in [("harness", HARNESS_ENV), ("model", MODEL_ENV)] {
        if let Some(v) = env(var)
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty())
        {
            args.insert(key.into(), json!(v));
        }
    }
    args
}

/// A refused exchange, in a sentence that names the profile and its grant.
fn exchange_refusal(
    profile: &str,
    grant: &str,
    label: &str,
    server: &str,
    e: McpError,
) -> anyhow::Error {
    let cannot = format!("The profile `{profile}` cannot act:");
    let listed = "Settings › Agent grants on the server lists your seat grants";
    let fix = format!("set another with `carbon --profile {profile} config set grant <grant>`");
    if let McpError::Rpc {
        code,
        message,
        data,
    } = &e
    {
        let field = |k: &str| {
            data.as_ref()
                .and_then(|d| d["fields"][k].as_str())
                .map(str::to_owned)
        };
        // zaru ITEM-1065: the seat is at its session cap; the server's
        // sentence names the cap.
        if field("seat").as_deref() == Some("session_cap") {
            return anyhow!(
                "{cannot} its seat grant {grant} opens no session `{label}`: {message}"
            );
        }
        let sentence = match (
            *code,
            field("grant").as_deref(),
            field("lifetime_seconds").as_deref(),
        ) {
            (-32003, _, _) => Some(format!(
                "{cannot} no seat grant {grant} is yours on {server}. {listed}; {fix}."
            )),
            (-32002, Some("grant_revoked"), _) => Some(format!(
                "{cannot} its seat grant {grant} was revoked. {listed}; {fix}."
            )),
            (-32002, Some("grant_expired"), _) => Some(format!(
                "{cannot} its seat grant {grant} has expired. {listed}; {fix}."
            )),
            (-32002, _, Some("beyond_grant")) => Some(format!(
                "{cannot} the token life asked for is beyond seat grant {grant}."
            )),
            (-32002, _, _) => Some(format!(
                "{cannot} the server refused to exchange under seat grant {grant}: {message}"
            )),
            _ => None,
        };
        if let Some(sentence) = sentence {
            return anyhow!(sentence);
        }
    }
    anyhow!(e).context(format!(
        "{cannot} the exchange under seat grant {grant} failed"
    ))
}

/// Run a child to its end; its exit code is carbon's.
fn run_child(mut cmd: std::process::Command, program: &str) -> Result<ExitCode> {
    let status = cmd
        .status()
        .with_context(|| format!("cannot run {program}"))?;
    Ok(match status.code() {
        Some(0) => ExitCode::SUCCESS,
        Some(c) => ExitCode::from(u8::try_from(c).unwrap_or(EXIT_ERROR)),
        None => ExitCode::from(EXIT_ERROR),
    })
}

async fn exec_cmd(ctx: &Ctx, a: ExecArgs) -> Result<ExitCode> {
    let (program, args) = a
        .command
        .split_first()
        .ok_or_else(|| anyhow!("no command: `carbon exec -- <command> [args...]`"))?;
    let mut cmd = child_with_carbon_env(ctx, program.as_ref()).await?;
    cmd.args(args);
    run_child(cmd, program)
}

// ------------------------------------------------------------ child seats

/// How often a spawn renews the parent's and the child's seat leases while
/// the child runs: well inside the server's 30-minute lease. The child's
/// beat is `seats.whoami` with its own token, which every child holds
/// (zaru ITEM-988).
#[cfg(unix)]
const SPAWN_HEARTBEAT: u64 = 300;

/// The environment variable naming the child's MCP client config.
pub const MCP_CONFIG_ENV: &str = "CARBON_MCP_CONFIG";

/// `<uuid>` or `<uuid>:<tree_path>:<lane>`, as `tokens.spawn` takes a workspace.
#[cfg(unix)]
fn reach_arg(raw: &str) -> Result<Value> {
    let mut parts = raw.splitn(3, ':');
    let ws = parts.next().unwrap_or("").trim();
    if ws.is_empty() {
        bail!("--reach {raw:?}: name a workspace UUID");
    }
    match (parts.next(), parts.next()) {
        (None, None) => Ok(json!({"workspace_id": ws})),
        (Some(path), Some(lane)) if !path.is_empty() && !lane.is_empty() => {
            Ok(json!({"workspace_id": ws, "tree_path": path, "lane_label": lane}))
        }
        _ => bail!("--reach {raw:?}: name <uuid>, or <uuid>:<tree_path>:<lane>"),
    }
}

/// A record's key, `ITEM-12`: uppercase letters and digits, a dash, a number.
#[cfg(unix)]
fn is_record_key(s: &str) -> bool {
    match s.split_once('-') {
        Some((kind, n)) => {
            kind.starts_with(|c: char| c.is_ascii_uppercase())
                && kind
                    .chars()
                    .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit())
                && !n.is_empty()
                && n.chars().all(|c| c.is_ascii_digit())
        }
        None => false,
    }
}

/// `--brief` as `tokens.spawn` takes `brief` (Carbon SCM R8.15a): a record
/// by key or id, or else a page by path with an optional `#<heading>`, in
/// the child seat's own workspace, or in `workspace` (slug or UUID) as its
/// `target_workspace`.
#[cfg(unix)]
fn brief_arg(raw: &str, workspace: Option<&str>) -> Result<Value> {
    let named = raw.trim();
    let (target, anchor) = match named.split_once('#') {
        Some((t, a)) => (t.trim(), Some(a.trim())),
        None => (named, None),
    };
    if target.is_empty() || anchor == Some("") {
        bail!(
            "--brief {raw:?}: name a record by key (ITEM-12) or id, or a page by path, with #<heading> for one section"
        );
    }
    let record = is_record_key(target) || is_uuid(target);
    if record && anchor.is_some() {
        bail!("--brief {raw:?}: a #<heading> names a section of a page, not of a record");
    }
    let mut brief = Map::new();
    brief.insert(
        "target_kind".into(),
        json!(if record { "record" } else { "page" }),
    );
    brief.insert("target".into(), json!(target));
    if let Some(a) = anchor {
        brief.insert("anchor".into(), json!(a));
    }
    if let Some(w) = workspace {
        let w = w.trim();
        if w.is_empty() {
            bail!("--brief-workspace: name the workspace the brief is in, by slug or UUID");
        }
        brief.insert("target_workspace".into(), json!({ "workspace": w }));
    }
    Ok(Value::Object(brief))
}

/// The child's own directory: private to this user (0700), named at random
/// under the temporary directory.
#[cfg(unix)]
fn spawn_dir(label: &str) -> Result<PathBuf> {
    use std::os::unix::fs::DirBuilderExt as _;
    let mut rnd = [0u8; 8];
    getrandom::getrandom(&mut rnd)
        .map_err(|e| anyhow!("no randomness for the child's directory: {e}"))?;
    let dir = std::env::temp_dir().join(format!("carbon-spawn-{label}-{}", hex::encode(rnd)));
    let mut b = std::fs::DirBuilder::new();
    b.mode(0o700);
    b.create(&dir)
        .with_context(|| format!("cannot create the child's directory {}", dir.display()))?;
    Ok(dir)
}

/// The child's files: a CLI config whose one profile is the child's, backed
/// by the broker's socket, and an MCP client config whose one server is
/// `carbon mcp proxy` under that profile. Neither holds a secret, and the
/// only credential either reaches is the child's own (Carbon Forge ADR-0234
/// D3, D6, as amended 2026-12-19).
#[cfg(unix)]
fn write_child_files(
    dir: &std::path::Path,
    label: &str,
    server: &str,
    workspace: Option<&str>,
    instance: Option<&str>,
    socket: &std::path::Path,
) -> Result<(PathBuf, PathBuf)> {
    let mut cfg = Config::default();
    cfg.create(
        label,
        Settings {
            server: Some(server.to_string()),
            workspace: workspace.map(str::to_owned),
            instance: instance.map(str::to_owned),
            broker: Some(socket.display().to_string()),
            ..Settings::default()
        },
    )?;
    cfg.activate(label)?;
    let config_path = dir.join("config.toml");
    config::save(&config_path, &cfg)?;
    let exe =
        std::env::current_exe().context("cannot name this carbon for the child's MCP config")?;
    let mcp = json!({
        "mcpServers": {
            "carbon": {
                "type": "stdio",
                "command": exe.display().to_string(),
                "args": ["--profile", label, "mcp", "proxy"],
                "env": {"CARBON_CONFIG": config_path.display().to_string()}
            }
        }
    });
    let mcp_path = dir.join(".mcp.json");
    std::fs::write(
        &mcp_path,
        format!("{}\n", serde_json::to_string_pretty(&mcp)?),
    )
    .with_context(|| format!("cannot write {}", mcp_path.display()))?;
    Ok((config_path, mcp_path))
}

/// A client that never traces: its answers hold a secret.
#[cfg(unix)]
fn quiet_client(ctx: &Ctx, server: &str, token: auth::Token) -> Result<McpClient> {
    Ok(McpClient::new(ClientOptions {
        endpoint: server.to_string(),
        token: Some(token),
        debug: false,
        ignore_version: ctx.ignore_version,
    })?)
}

/// The session's token that spawns and renews the child, with its expiry
/// (unix seconds): the one the profile holds while it is fresh, else one
/// exchanged now. `force` exchanges now whatever is held: a handover to a
/// new session of the same seat, to which the server carries the session's
/// live children (ADR-0234 D2, amended 2026-12-19).
#[cfg(unix)]
async fn parent_token(ctx: &Ctx, server: &str, grant: &str, force: bool) -> Result<auth::Held> {
    if !force {
        if let Some(h) = auth::held_get(server, &ctx.profile, ctx.session.as_deref(), grant)
            .await
            .filter(|h| h.fresh(crate::oauth::now()))
        {
            return Ok(h);
        }
    }
    exchange(ctx, server, grant).await
}

/// A call with the session's token, untraced. A token the server no longer
/// takes is exchanged again once.
#[cfg(unix)]
async fn parent_call(
    ctx: &Ctx,
    server: &str,
    grant: &str,
    parent: &tokio::sync::Mutex<auth::Held>,
    tool: &str,
    args: Value,
) -> Result<Value> {
    let mut held = parent.lock().await;
    match quiet_client(ctx, server, held.token.clone())?
        .call_tool(tool, args.clone())
        .await
    {
        Err(e) if e.is_auth() => {
            *held = parent_token(ctx, server, grant, true).await?;
            Ok(quiet_client(ctx, server, held.token.clone())?
                .call_tool(tool, args)
                .await?)
        }
        other => Ok(other?),
    }
}

/// When to renew a token expiring `expires_in` seconds after `from`: at the
/// later half of its life, and at least five minutes before its end.
#[cfg(unix)]
fn renew_at(from: i64, expires_in: i64) -> i64 {
    from + expires_in - std::cmp::min(300, expires_in / 2)
}

/// The child's token and when it ends, from a `tokens.spawn` answer.
#[cfg(unix)]
fn spawned_token(v: &Value) -> Result<(auth::Token, i64)> {
    let secret = auth::Token::new(
        v.get("secret")
            .and_then(Value::as_str)
            .ok_or_else(|| anyhow!("tokens.spawn answered no secret"))?,
    )?;
    let expires_in = v
        .get("expires_in")
        .and_then(Value::as_i64)
        .ok_or_else(|| anyhow!("tokens.spawn answered no expires_in"))?;
    Ok((secret, expires_in))
}

/// `carbon spawn --seat <label> … -- <command>` (Carbon Forge ADR-0234 D4.1,
/// amended 2026-12-19): mint the child, run the command as it, broker and
/// renew its token while it runs, and end it when the command exits.
#[cfg(unix)]
async fn spawn_cmd(ctx: &Ctx, a: SpawnArgs) -> Result<ExitCode> {
    let server = ctx.server();
    let Some(grant) = ctx.settings.grant.clone() else {
        bail!(
            "carbon spawn runs under a profile backed by a seat grant that allows spawning; the profile `{}` names no grant (`carbon --profile <name> config set grant <grant>`).",
            ctx.profile
        );
    };
    let (program, rest) = a.command.split_first().ok_or_else(|| {
        anyhow!("no command: `carbon spawn --seat <label> -- <command> [args...]`")
    })?;
    let harness = a.harness.clone().unwrap_or_else(|| {
        std::path::Path::new(program)
            .file_name()
            .map(|f| f.to_string_lossy().into_owned())
            .unwrap_or_else(|| program.clone())
    });
    let mut args = Map::new();
    args.insert("harness".into(), json!(harness));
    args.insert("client".into(), json!(client_name()));
    if !a.reach.is_empty() {
        let reach = a
            .reach
            .iter()
            .map(|r| reach_arg(r))
            .collect::<Result<Vec<_>>>()?;
        args.insert("workspaces".into(), Value::Array(reach));
    }
    if !a.tools.is_empty() {
        args.insert("tools".into(), json!(a.tools));
    }
    if let Some(r) = &a.role_cap {
        args.insert("role_cap".into(), json!(r));
    }
    if let Some(l) = a.lifetime {
        args.insert("lifetime_seconds".into(), json!(l));
    }
    if let Some(m) = &a.model {
        args.insert("model".into(), json!(m));
    }
    // R8.15a: the brief goes with the spawn only; a renewal keeps it, and a
    // proposal already holds it.
    let mut first = args.clone();
    match &a.proposal {
        Some(key) => {
            first.insert("proposal".into(), json!(key));
        }
        None => {
            first.insert("label".into(), json!(a.seat));
            if let Some(b) = &a.brief {
                first.insert("brief".into(), brief_arg(b, a.brief_workspace.as_deref())?);
            }
        }
    }

    // The session's token mints the child; no answer is ever traced.
    let parent = tokio::sync::Mutex::new(parent_token(ctx, &server, &grant, false).await?);
    let spawn_refused =
        |e: anyhow::Error| e.context(format!("the spawn of {} was refused", a.seat));
    let mut v = parent_call(
        ctx,
        &server,
        &grant,
        &parent,
        "tokens.spawn",
        Value::Object(first),
    )
    .await
    .map_err(spawn_refused)?;
    // R8.15b, R13.20a: a child seat an agent makes waits on a person. Run
    // nothing until it is accepted; ask again with the proposal.
    if v["proposed"].as_bool() == Some(true) {
        let key = v["proposal"]["key"]
            .as_str()
            .ok_or_else(|| anyhow!("tokens.spawn proposed the child seat but named no proposal"))?
            .to_string();
        eprintln!(
            "carbon spawn: {}",
            v["message"]
                .as_str()
                .unwrap_or("the child seat waits on a person's acceptance")
        );
        let resume = format!(
            "carbon spawn --seat {} --proposal {key} -- <command>",
            a.seat
        );
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(a.wait);
        let mut poll = args.clone();
        poll.insert("proposal".into(), json!(key));
        while v["proposed"].as_bool() == Some(true) {
            if std::time::Instant::now() >= deadline {
                bail!("{key} still waits for its decision; run `{resume}` to keep waiting.");
            }
            tokio::time::sleep(std::time::Duration::from_secs(a.interval)).await;
            v = parent_call(
                ctx,
                &server,
                &grant,
                &parent,
                "tokens.spawn",
                Value::Object(poll.clone()),
            )
            .await
            .map_err(spawn_refused)?;
        }
    }
    let (secret, expires_in) = spawned_token(&v)?;
    let token_id = v["token_id"].as_str().unwrap_or_default().to_string();
    let seat_key = v["seat"]["key"].as_str().unwrap_or_default().to_string();
    let parent_seat = v["parent_seat"]["label"]
        .as_str()
        .unwrap_or_default()
        .to_string();

    // The child's own token and its id, as renewed: it renews and ends the
    // child (R13.21).
    let held = tokio::sync::Mutex::new((secret.clone(), token_id.clone()));
    let workspace = ctx.workspace().ok();
    let instance = ctx.instance();
    let run = async {
        let dir = spawn_dir(&a.seat)?;
        let out = async {
            let socket = dir.join(crate::broker::SOCKET);
            let broker = crate::broker::Broker::start(&socket, secret)?;
            let (config_path, mcp_path) = write_child_files(
                &dir,
                &a.seat,
                &server,
                workspace.as_deref(),
                instance.as_deref(),
                &socket,
            )?;
            eprintln!(
                "carbon spawn: child seat {} ({seat_key}) under {parent_seat}, token {token_id}; profile {} in {}",
                a.seat,
                a.seat,
                dir.display()
            );
            // The child's environment names its profile and files; no
            // credential, the person's, the session's or its own, is in it.
            let mut cmd = tokio::process::Command::new(program);
            cmd.args(rest)
                .env_remove(auth::TOKEN_ENV)
                .env("CARBON_SERVER", &server)
                .env(auth::PROFILE_ENV, &a.seat)
                .env(config::CONFIG_ENV, &config_path)
                .env(MCP_CONFIG_ENV, &mcp_path)
                .env("CARBON_SPAWN_DIR", &dir)
                .env("CARBON_SEAT", &a.seat)
                .env_remove("CARBON_TREE");
            match &workspace {
                Some(w) => cmd.env("CARBON_WORKSPACE", w),
                None => cmd.env_remove("CARBON_WORKSPACE"),
            };
            match &instance {
                Some(i) => cmd.env("CARBON_INSTANCE", i),
                None => cmd.env_remove("CARBON_INSTANCE"),
            };
            if let Some(t) = &ctx.tree {
                cmd.env("CARBON_TREE", t);
            }
            let mut child = cmd
                .spawn()
                .with_context(|| format!("cannot run {program}"))?;
            let ws = workspace.as_deref();
            let beat_args = ws.map_or_else(|| json!({}), |w| json!({"workspace": w}));
            child_beat(ctx, &server, &held, &beat_args).await;
            let now = crate::oauth::now();
            let mut renew = renew_at(now, expires_in);
            let mut beat = now + SPAWN_HEARTBEAT as i64;
            let status = loop {
                let next = std::cmp::max(std::cmp::min(renew, beat) - crate::oauth::now(), 0);
                tokio::select! {
                    s = child.wait() => break s.with_context(|| format!("cannot wait for {program}"))?,
                    // Ctrl-C reaches the child too; carbon waits for it to
                    // end, then ends the child seat.
                    _ = tokio::signal::ctrl_c() => continue,
                    _ = tokio::time::sleep(std::time::Duration::from_secs(next as u64)) => {}
                }
                let now = crate::oauth::now();
                if now >= renew {
                    renew = match renew_child(ctx, &server, &a.seat, &held, &broker).await {
                        Ok(at) => at,
                        Err(e) if refused(&e) => {
                            // R13.21: a refused renewal stops the broker, so
                            // the child fails closed; it is not tried again.
                            broker.stop();
                            eprintln!("carbon spawn: the server refused to renew the token of child seat {}, so its broker stopped: {}", a.seat, reason(&e));
                            i64::MAX
                        }
                        Err(e) => {
                            eprintln!("carbon spawn: could not renew the token of child seat {}: {e:#}; retrying in a minute", a.seat);
                            now + 60
                        }
                    };
                }
                if now >= beat {
                    // The session's own token as held: a beat never
                    // exchanges again (R13.21), so a lapsed session token
                    // stops nothing.
                    let token = parent.lock().await.token.clone();
                    if let Ok(c) = quiet_client(ctx, &server, token) {
                        let _ = c.call_tool("cortex.ground", beat_args.clone()).await;
                    }
                    if renew != i64::MAX {
                        child_beat(ctx, &server, &held, &beat_args).await;
                    }
                    beat = now + SPAWN_HEARTBEAT as i64;
                }
            };
            broker.stop();
            Ok::<_, anyhow::Error>(status)
        }
        .await;
        let _ = std::fs::remove_dir_all(&dir);
        out
    }
    .await;

    // The child ends with its command, whatever its exit: its session is
    // closed, its token revoked, and its seat's retirement proposed to a
    // person (R8.17a). It ends itself, with its own token (R13.21, R8.17):
    // the session's may be long gone.
    let (own, own_id) = held.lock().await.clone();
    let ended = match quiet_client(ctx, &server, own) {
        Ok(c) => c
            .call_tool("tokens.end_spawn", json!({"token_id": own_id}))
            .await
            .map_err(anyhow::Error::from),
        Err(e) => Err(e),
    };
    let token_id = own_id;
    match &ended {
        // R8.17a, R13.20a: its retirement waits on a person.
        Ok(e) if e["proposal"]["key"].is_string() && e["ended"].as_bool() != Some(true) => {
            match e["message"].as_str() {
                Some(m) => eprintln!("carbon spawn: {m}"),
                None => eprintln!(
                    "carbon spawn: retiring child seat {} is proposed as {} and waits on a person's acceptance",
                    a.seat,
                    e["proposal"]["key"].as_str().unwrap_or_default()
                ),
            }
        }
        Ok(_) => eprintln!(
            "carbon spawn: child seat {} ({seat_key}) ended; its token is revoked",
            a.seat
        ),
        Err(e) => eprintln!(
            "carbon spawn: could not end child seat {} ({seat_key}): {e:#}. Its token is no longer served; end it with `carbon call tokens.end_spawn '{{\"token_id\":\"{token_id}\"}}'`.",
            a.seat
        ),
    }
    let status = run?;
    Ok(match status.code() {
        Some(0) if ended.is_ok() => ExitCode::SUCCESS,
        Some(0) => ExitCode::from(EXIT_ERROR),
        Some(c) => ExitCode::from(u8::try_from(c).unwrap_or(EXIT_ERROR)),
        None => ExitCode::from(EXIT_ERROR),
    })
}

#[cfg(not(unix))]
async fn spawn_cmd(_ctx: &Ctx, _a: SpawnArgs) -> Result<ExitCode> {
    bail!(
        "carbon spawn needs a Unix socket for the child's token broker, which this platform has not"
    )
}

/// Renew the child's token (`tokens.renew`, R8.18, R13.21) with the child's
/// own current token: the server mints a fresh one for the same child seat
/// and session, within the grant and not bounded by the session's token,
/// and revokes the one presented. The fresh token is swapped in atomically
/// and the replaced one never presented again. Answers when to renew next.
#[cfg(unix)]
async fn renew_child(
    ctx: &Ctx,
    server: &str,
    seat: &str,
    held: &tokio::sync::Mutex<(auth::Token, String)>,
    broker: &crate::broker::Broker,
) -> Result<i64> {
    let mut own = held.lock().await;
    let v = quiet_client(ctx, server, own.0.clone())?
        .call_tool("tokens.renew", json!({}))
        .await?;
    let (secret, expires_in) = spawned_token(&v)?;
    broker.replace(secret.clone()).await;
    *own = (
        secret,
        v["token_id"].as_str().unwrap_or_default().to_string(),
    );
    if ctx.debug {
        eprintln!(
            "# renewed the token of child seat {seat}: {} for {expires_in} seconds",
            v["token_id"].as_str().unwrap_or("?")
        );
    }
    Ok(renew_at(crate::oauth::now(), expires_in))
}

/// The child's heartbeat (zaru ITEM-988): `seats.whoami` with its own
/// token renews its session's lease through long local work. Best effort.
#[cfg(unix)]
async fn child_beat(
    ctx: &Ctx,
    server: &str,
    held: &tokio::sync::Mutex<(auth::Token, String)>,
    args: &Value,
) {
    let token = held.lock().await.0.clone();
    if let Ok(c) = quiet_client(ctx, server, token) {
        let _ = c.call_tool("seats.whoami", args.clone()).await;
    }
}

/// True when the server answered a renewal with a refusal, not when it
/// could not be reached: a refusal is final (R13.21).
#[cfg(unix)]
fn refused(e: &anyhow::Error) -> bool {
    e.chain().any(|c| {
        c.downcast_ref::<McpError>().is_some_and(|m| {
            matches!(
                m,
                McpError::Rpc { .. } | McpError::Tool { .. } | McpError::Http { .. }
            )
        })
    })
}

/// The server's sentence for a refusal.
#[cfg(unix)]
fn reason(e: &anyhow::Error) -> String {
    for c in e.chain() {
        match c.downcast_ref::<McpError>() {
            Some(McpError::Rpc { message, .. } | McpError::Tool { message, .. }) => {
                return message.clone();
            }
            Some(other) => return other.to_string(),
            None => {}
        }
    }
    format!("{e:#}")
}

/// `carbon mcp proxy` under a broker-backed profile (ADR-0234 D6, amended
/// 2026-12-19).
async fn mcp_proxy_cmd(ctx: &Ctx) -> Result<ExitCode> {
    let Some(socket) = ctx.settings.broker.clone() else {
        bail!(
            "carbon mcp proxy runs under a spawned child's profile, whose token broker it asks; the profile `{}` has none.",
            ctx.profile
        );
    };
    crate::broker::proxy(&ctx.server(), std::path::Path::new(&socket)).await?;
    Ok(ExitCode::SUCCESS)
}

/// `carbon <name> [args...]`: run the extension `carbon-<name>` (ADR-0009 D6).
/// `main` has already refused a name with no extension on PATH.
async fn extension_cmd(ctx: &Ctx, args: Vec<OsString>) -> Result<ExitCode> {
    let (name, rest) = args
        .split_first()
        .ok_or_else(|| anyhow!("internal: no extension name"))?;
    let name = name.to_string_lossy().into_owned();
    let path = crate::extension::find(&name, crate::extension::path_var().as_deref())
        .ok_or_else(|| anyhow!("no carbon-{name} on PATH"))?;
    let mut cmd = child_with_carbon_env(ctx, path.as_os_str()).await?;
    cmd.args(rest);
    run_child(cmd, &format!("carbon-{name}"))
}

// ------------------------------------------------------------------ cuts

async fn cut_cmd(ctx: &Ctx, a: CutArgs) -> Result<ExitCode> {
    let s = ctx.session().await?;
    let (tool, args) = match a.cmd {
        Some(CutCmd::Notes {
            to,
            from,
            globs,
            limit,
            offset,
        }) => {
            let mut m = Map::new();
            m.insert("to".into(), json!(to));
            put(&mut m, "from", from.map(|f| json!(f)));
            if !globs.is_empty() {
                m.insert("path_glob".into(), json!(globs));
            }
            put(&mut m, "limit", limit.map(|l| json!(l)));
            put(&mut m, "offset", offset.map(|o| json!(o)));
            ("cuts.notes", m)
        }
        Some(CutCmd::List { limit, offset }) => {
            let mut m = Map::new();
            put(&mut m, "limit", limit.map(|l| json!(l)));
            put(&mut m, "offset", offset.map(|o| json!(o)));
            ("cuts.list", m)
        }
        Some(CutCmd::Prepare { name }) => {
            let mut m = Map::new();
            m.insert("name".into(), json!(name));
            ("snapshots.prepare", m)
        }
        Some(CutCmd::Approve {
            candidate,
            failure,
            note,
        }) => {
            let mut m = Map::new();
            m.insert("candidate".into(), json!(candidate));
            if failure {
                m.insert("conclusion".into(), json!("failure"));
            }
            put(&mut m, "note", note.map(|n| json!(n)));
            ("snapshots.approve", m)
        }
        None => {
            // carbon-scm ADR-0010 D7: a cut names itself and its scope.
            let Some(name) = a.name else {
                bail!(
                    "carbon cut names the cut it seals: carbon cut <NAME> (with --candidate, the candidate's cut name). A snapshot is permanent, so an unnamed one is never cut"
                );
            };
            let mut m = Map::new();
            m.insert("name".into(), json!(name));
            m.insert("scope".into(), json!("workspace"));
            put(&mut m, "candidate", a.candidate.map(|c| json!(c)));
            ("snapshots.cut", m)
        }
    };
    let v = s.call(tool, Value::Object(args)).await?;
    emit(ctx.json, &v, output::summary);
    ok()
}

// ------------------------------------------------------------------ archive

async fn archive_cmd(ctx: &Ctx, cmd: ArchiveCmd) -> Result<ExitCode> {
    if let ArchiveCmd::Publish { cut, trees, wait } = cmd {
        return publish_cmd(ctx, cut, trees, wait).await;
    }
    // carbon-scm ADR-0010 D8: an approval names only its pending, and a
    // listing names a tree only when one is given.
    let cmd = match cmd {
        ArchiveCmd::Approve {
            pending,
            failure,
            note,
        } => {
            let mut m = Map::new();
            m.insert("pending".into(), json!(pending));
            if failure {
                m.insert("conclusion".into(), json!("failure"));
            }
            put(&mut m, "note", note.map(|n| json!(n)));
            let v = ctx
                .session()
                .await?
                .call("archives.approve", Value::Object(m))
                .await?;
            emit(ctx.json, &v, output::summary);
            return ok();
        }
        ArchiveCmd::Pending {
            state,
            awaiting,
            limit,
        } => {
            let mut m = Map::new();
            put(&mut m, "tree", ctx.tree.clone().map(|t| json!(t)));
            put(&mut m, "state", state.map(|s| json!(s)));
            put(&mut m, "awaiting", awaiting.map(|a| json!(a)));
            put(&mut m, "limit", limit.map(|l| json!(l)));
            let v = ctx
                .session()
                .await?
                .call("archives.pending", Value::Object(m))
                .await?;
            emit(ctx.json, &v, output::summary);
            return ok();
        }
        other => other,
    };
    let tree = ctx.tree(None)?;
    let s = ctx.session().await?;
    let mut args = Map::new();
    args.insert("tree".into(), json!(tree));
    let tool = match cmd {
        ArchiveCmd::Publish { .. } | ArchiveCmd::Approve { .. } | ArchiveCmd::Pending { .. } => {
            unreachable!("handled above")
        }
        ArchiveCmd::Render {
            cut,
            revision,
            pending,
        } => {
            put(&mut args, "cut", cut.map(|c| json!(c)));
            put(&mut args, "revision_id", revision.map(|r| json!(r)));
            put(&mut args, "pending", pending.map(|p| json!(p)));
            "archives.render"
        }
        ArchiveCmd::Prepare {
            action,
            cut,
            revision,
        } => {
            args.insert("action".into(), json!(action));
            put(&mut args, "cut", cut.map(|c| json!(c)));
            put(&mut args, "revision_id", revision.map(|r| json!(r)));
            "archives.prepare"
        }
        ArchiveCmd::Push {
            rewrite_history,
            expect_remote_main,
            pending,
            cut,
            wait,
        } => {
            put(&mut args, "pending", pending.map(|p| json!(p)));
            if rewrite_history {
                args.insert("rewrite_history".into(), json!(true));
            }
            put(
                &mut args,
                "expect_remote_main",
                expect_remote_main.map(|e| json!(e)),
            );
            let v = s.call("archives.push", Value::Object(args)).await?;
            if !wait.wait {
                emit(ctx.json, &v, output::summary);
                return ok();
            }
            eprintln!(
                "{tree}: push queued (job {})",
                v.get("job_id").and_then(Value::as_str).unwrap_or("-")
            );
            let (cut, first) = resolve_cut(&s, &tree, cut).await?;
            return watch_deploys(ctx, &s, vec![Target::new(tree, cut, Some(first))], &wait).await;
        }
        ArchiveCmd::Verify { cut, revision } => {
            put(&mut args, "cut", cut.map(|c| json!(c)));
            put(&mut args, "revision_id", revision.map(|r| json!(r)));
            "archives.verify"
        }
        ArchiveCmd::DeployStatus { cut, wait } => {
            let (cut, first) = resolve_cut(&s, &tree, cut).await?;
            if wait.wait {
                return watch_deploys(ctx, &s, vec![Target::new(tree, cut, Some(first))], &wait)
                    .await;
            }
            emit(ctx.json, &first, |v| deploy::render(&tree, v));
            return ok();
        }
    };
    let v = s.call(tool, Value::Object(args)).await?;
    emit(ctx.json, &v, output::summary);
    if tool == "archives.verify" && v.get("status").and_then(Value::as_str) == Some("conflict") {
        return Ok(ExitCode::from(EXIT_VERIFY));
    }
    ok()
}

/// `archives.deploy_status` for a tree and cut.
async fn deploy_status(s: &Session, tree: &str, cut: &str) -> Result<Value> {
    s.call("archives.deploy_status", json!({"tree": tree, "cut": cut}))
        .await
        .map_err(Into::into)
}

/// The cut to follow: the one given, or the newest of the workspace's cuts
/// that is rendered for this tree. Answers the cut and its first status.
async fn resolve_cut(s: &Session, tree: &str, cut: Option<String>) -> Result<(String, Value)> {
    if let Some(c) = cut {
        let v = deploy_status(s, tree, &c).await?;
        return Ok((c, v));
    }
    let list = s.call("cuts.list", json!({"limit": 25})).await?;
    let names: Vec<String> = list
        .get("cuts")
        .and_then(Value::as_array)
        .map(|cs| {
            cs.iter()
                .filter_map(|c| c.get("name").and_then(Value::as_str).map(str::to_owned))
                .collect()
        })
        .unwrap_or_default();
    for name in names {
        match deploy_status(s, tree, &name).await {
            Ok(v) => return Ok((name, v)),
            Err(e) if format!("{e:#}").to_lowercase().contains("not rendered") => continue,
            Err(e) => return Err(e),
        }
    }
    bail!("none of the workspace's 25 newest cuts is rendered for {tree}; pass --cut <name>")
}

/// One deploy being followed.
struct Target {
    tree: String,
    cut: String,
    last: Option<Value>,
    errors: u32,
    outcome: Option<Outcome>,
    /// Runs the cut's commit already had before this push (publish only).
    prior: Vec<String>,
    /// Whether those earlier runs all succeeded.
    prior_ok: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Outcome {
    Success,
    Failure,
    NoRuns,
    TimedOut,
    /// The remote already had the commit: this push started no run.
    AlreadyPushed,
}

impl Outcome {
    fn word(self) -> &'static str {
        match self {
            Outcome::Success => "success",
            Outcome::Failure => "failure",
            Outcome::NoRuns => "no_runs",
            Outcome::TimedOut => "timed_out",
            Outcome::AlreadyPushed => "already_pushed",
        }
    }
}

impl Target {
    fn new(tree: String, cut: String, first: Option<Value>) -> Self {
        Self {
            tree,
            cut,
            last: first,
            errors: 0,
            outcome: None,
            prior: Vec::new(),
            prior_ok: false,
        }
    }

    fn label(&self) -> String {
        format!("{}@{}", self.tree, self.cut)
    }
}

/// Follow each target's Actions runs until all have finished, printing each
/// run's change of state to stderr. Exit 0 when every deploy succeeded.
async fn watch_deploys(
    ctx: &Ctx,
    s: &Session,
    mut targets: Vec<Target>,
    w: &WaitArgs,
) -> Result<ExitCode> {
    let started = std::time::Instant::now();
    // The first readings, as already fetched.
    for t in &mut targets {
        if let Some(v) = t.last.clone() {
            for line in deploy::changes(&t.label(), None, &v) {
                eprintln!("{line}");
            }
            if Phase::of(&v).finished() {
                t.outcome = Some(outcome_of(&v));
            }
        }
    }
    let mut waiting_since: Vec<Option<std::time::Instant>> = vec![None; targets.len()];
    while targets.iter().any(|t| t.outcome.is_none()) {
        if started.elapsed() >= w.timeout {
            for t in targets.iter_mut().filter(|t| t.outcome.is_none()) {
                t.outcome = Some(Outcome::TimedOut);
            }
            break;
        }
        tokio::time::sleep(w.interval).await;
        for (i, t) in targets.iter_mut().enumerate() {
            if t.outcome.is_some() {
                continue;
            }
            let v = match deploy_status(s, &t.tree, &t.cut).await {
                Ok(v) => {
                    t.errors = 0;
                    deploy::without_runs(&v, &t.prior)
                }
                Err(e) => {
                    t.errors += 1;
                    if t.errors >= 3 {
                        return Err(e.context(format!("reading the deploy of {}", t.label())));
                    }
                    eprintln!("{}: could not read the deploy ({e:#}); retrying", t.label());
                    continue;
                }
            };
            for line in deploy::changes(&t.label(), t.last.as_ref(), &v) {
                eprintln!("{line}");
            }
            let phase = Phase::of(&v);
            if phase.finished() {
                t.outcome = Some(outcome_of(&v));
            } else if phase == Phase::Waiting {
                let since = *waiting_since[i].get_or_insert_with(std::time::Instant::now);
                if since.elapsed() >= w.no_runs_grace {
                    t.outcome = Some(if t.prior.is_empty() {
                        Outcome::NoRuns
                    } else {
                        Outcome::AlreadyPushed
                    });
                }
            } else {
                waiting_since[i] = None;
            }
            t.last = Some(v);
        }
    }
    // A commit pushed before starts nothing: the commit stands as its earlier
    // runs left it, so it is as good as they were.
    let all_ok = targets.iter().all(|t| {
        t.outcome == Some(Outcome::Success)
            || (t.outcome == Some(Outcome::AlreadyPushed) && t.prior_ok)
    });
    if ctx.json {
        let out: Vec<Value> = targets
            .iter()
            .map(|t| {
                json!({
                    "tree": t.tree,
                    "cut": t.cut,
                    "outcome": t.outcome.map(Outcome::word),
                    "status": t.last,
                })
            })
            .collect();
        println!(
            "{}",
            output::json(&json!({"deploys": out, "success": all_ok}))
        );
    } else {
        for t in &targets {
            let empty = json!({"cut": t.cut});
            println!(
                "{}",
                deploy::render(&t.tree, t.last.as_ref().unwrap_or(&empty))
            );
            match t.outcome {
                Some(Outcome::NoRuns) => println!(
                    "  no Actions runs appeared within {}s: the push may still be queued, or the remote has no workflow for this commit",
                    w.no_runs_grace.as_secs()
                ),
                Some(Outcome::AlreadyPushed) => println!(
                    "  this cut renders to a commit the remote already had, so the push started no run and nothing was deployed; its earlier runs are not this push's. A build that reads live data needs its workflow run again"
                ),
                Some(Outcome::TimedOut) => println!(
                    "  still unfinished after {}s (--timeout)",
                    w.timeout.as_secs()
                ),
                _ => {}
            }
        }
    }
    Ok(if all_ok {
        ExitCode::SUCCESS
    } else {
        ExitCode::from(EXIT_ERROR)
    })
}

fn outcome_of(v: &Value) -> Outcome {
    match Phase::of(v) {
        Phase::Success => Outcome::Success,
        _ => Outcome::Failure,
    }
}

/// `carbon archive publish`: render the cut and queue its push for each tree,
/// stopping at the first refusal; then, with --wait, follow every deploy.
async fn publish_cmd(
    ctx: &Ctx,
    cut: String,
    trees: Vec<String>,
    wait: WaitArgs,
) -> Result<ExitCode> {
    let trees = if trees.is_empty() {
        vec![ctx.tree(None)?]
    } else {
        trees
    };
    let s = ctx.session().await?;
    let mut published = Vec::new();
    let mut priors: Vec<(Vec<String>, bool)> = Vec::new();
    for tree in &trees {
        let r = s
            .call("archives.render", json!({"tree": tree, "cut": cut}))
            .await
            .map_err(|e| {
                anyhow!(e).context(format!(
                    "rendering {tree} at cut {cut}; nothing was pushed for it"
                ))
            })?;
        let commit = r.get("commit_sha1").and_then(Value::as_str).unwrap_or("-");
        eprintln!(
            "{tree}: rendered cut {cut} as commit {}",
            &commit[..commit.len().min(12)]
        );
        // The runs the commit already has, before this push: a commit the remote
        // already holds starts none of its own (--wait must not report those).
        let before = if wait.wait {
            deploy_status(&s, tree, &cut).await.ok()
        } else {
            None
        };
        let prior: Vec<String> = before
            .as_ref()
            .map(|v| deploy::runs(v).into_iter().map(|r| r.id).collect())
            .unwrap_or_default();
        let prior_ok = before
            .as_ref()
            .is_some_and(|v| Phase::of(v) == Phase::Success);
        if !prior.is_empty() {
            eprintln!(
                "{tree}: commit {} was pushed before; only runs this push starts count",
                &commit[..commit.len().min(12)]
            );
        }
        priors.push((prior, prior_ok));
        let p = s
            .call("archives.push", json!({"tree": tree}))
            .await
            .map_err(|e| anyhow!(e).context(format!("pushing {tree}")))?;
        eprintln!(
            "{tree}: push queued (job {})",
            p.get("job_id").and_then(Value::as_str).unwrap_or("-")
        );
        published.push(json!({"tree": tree, "cut": cut, "render": r, "push": p}));
    }
    if wait.wait {
        let targets = trees
            .iter()
            .zip(priors)
            .map(|(t, (prior, prior_ok))| Target {
                prior,
                prior_ok,
                ..Target::new(t.clone(), cut.clone(), None)
            })
            .collect();
        return watch_deploys(ctx, &s, targets, &wait).await;
    }
    let v = json!({"published": published});
    emit(ctx.json, &v, |_| {
        format!(
            "Published cut {cut} to {} tree{}; follow with `carbon archive deploy-status --cut {cut} --wait`.",
            trees.len(),
            if trees.len() == 1 { "" } else { "s" }
        )
    });
    ok()
}

// ------------------------------------------------------------------ seal

fn seal_verify_cmd(ctx: &Ctx, a: SealVerifyArgs) -> Result<ExitCode> {
    let parse_json = |p: &PathBuf, what: &str| -> Result<Value> {
        serde_json::from_slice(&read_input(p)?).with_context(|| format!("{what} is not JSON"))
    };
    let inputs = verify::Inputs {
        dir: a.dir.as_deref(),
        manifest: a.manifest,
        manifest_file: a
            .manifest_file
            .as_ref()
            .map(|p| parse_json(p, "the manifest file"))
            .transpose()?,
        commit: a.commit.as_ref().map(read_input).transpose()?,
        commit_id: a.commit_id,
        seal: a
            .seal_file
            .as_ref()
            .map(|p| parse_json(p, "the seal file"))
            .transpose()?,
        seal_hash: a.seal_hash,
        signature: a.signature,
        public_key: a.public_key,
        key_id: a.key_id,
    };
    let report = verify::run(inputs)?;
    let v = serde_json::to_value(&report)?;
    emit(ctx.json, &v, |_| verify::render(&report));
    Ok(match report.valid {
        Some(false) => ExitCode::from(EXIT_VERIFY),
        _ => ExitCode::SUCCESS,
    })
}

// ------------------------------------------------------------------ call

// ------------------------------------------------------------------ ledger

/// Totals over every batch of one `carbon ledger import`.
#[derive(Debug, Default, PartialEq)]
struct ImportTotals {
    lines: u64,
    imported: u64,
    skipped: u64,
    first_seq: Option<u64>,
    last_seq: Option<u64>,
    error: Option<(u64, String)>,
}

impl ImportTotals {
    /// Fold one `ledgers.import` answer in; false once a line stopped the import.
    fn add(&mut self, v: &Value) -> bool {
        let n = |k: &str| v.get(k).and_then(Value::as_u64);
        self.lines += n("lines").unwrap_or(0);
        self.imported += n("imported").unwrap_or(0);
        self.skipped += n("skipped_count").unwrap_or(0);
        if self.first_seq.is_none() {
            self.first_seq = n("first_seq");
        }
        if let Some(last) = n("last_seq") {
            self.last_seq = Some(last);
        }
        match v.get("error") {
            Some(Value::Object(e)) => {
                let line = e.get("line").and_then(Value::as_u64).unwrap_or(0);
                let message = e
                    .get("message")
                    .and_then(Value::as_str)
                    .unwrap_or("refused")
                    .to_owned();
                self.error = Some((line, message));
                false
            }
            _ => true,
        }
    }

    fn json(&self, dry_run: bool) -> Value {
        json!({
            "ok": self.error.is_none(),
            "dry_run": dry_run,
            "lines": self.lines,
            "imported": self.imported,
            "skipped_count": self.skipped,
            "first_seq": self.first_seq,
            "last_seq": self.last_seq,
            "error": self.error.as_ref().map(|(line, message)| json!({"line": line, "message": message})),
        })
    }
}

/// A ledger's archive or trash: one call, its answer printed.
async fn ledger_lifecycle(
    ctx: &Ctx,
    tool: &str,
    ledger: &str,
    note: Option<String>,
) -> Result<ExitCode> {
    let s = ctx.session().await?;
    let mut args = Map::new();
    args.insert("ledger".into(), json!(ledger));
    put(&mut args, "note", note.map(|n| json!(n)));
    let v = s.call(tool, Value::Object(args)).await?;
    emit(ctx.json, &v, output::summary);
    ok()
}

/// The arguments of `decisions.link`, as `carbon decision link` names them.
fn decision_link_args(a: DecisionLinkArgs) -> Value {
    let mut args = Map::new();
    args.insert("decision".into(), json!(a.decision));
    args.insert("kind".into(), json!(a.kind));
    args.insert("target".into(), json!(a.target));
    put(&mut args, "clause", a.clause.map(|n| json!(n)));
    put(
        &mut args,
        "target_clause",
        a.target_clause.map(|n| json!(n)),
    );
    if !a.clauses.is_empty() {
        args.insert("clauses".into(), json!(a.clauses));
    }
    if let Some(workspace) = a.target_workspace {
        let mut w = Map::new();
        w.insert("workspace".into(), json!(workspace));
        put(&mut w, "instance", a.target_instance.map(|i| json!(i)));
        args.insert("target_workspace".into(), Value::Object(w));
    }
    put(&mut args, "note", a.note.map(|n| json!(n)));
    Value::Object(args)
}

async fn decision_link_cmd(ctx: &Ctx, a: DecisionLinkArgs) -> Result<ExitCode> {
    let s = ctx.session().await?;
    let v = s.call("decisions.link", decision_link_args(a)).await?;
    emit(ctx.json, &v, output::summary);
    ok()
}

async fn decision_unlink_cmd(ctx: &Ctx, a: DecisionUnlinkArgs) -> Result<ExitCode> {
    let s = ctx.session().await?;
    let mut args = Map::new();
    args.insert("decision".into(), json!(a.decision));
    args.insert("link_id".into(), json!(a.link_id));
    put(&mut args, "note", a.note.map(|n| json!(n)));
    let v = s.call("decisions.unlink", Value::Object(args)).await?;
    emit(ctx.json, &v, output::summary);
    ok()
}

/// One seat as `carbon seats` prints it (R13.25): key, label, state (or
/// `retired`), parent (or `person`) and live sessions out of its cap.
fn seat_line(v: &Value) -> String {
    let state = if v["retired"].as_bool() == Some(true) {
        "retired".to_string()
    } else {
        field(v, "state")
    };
    let parent = match v["parent"]["label"].as_str() {
        Some(l) => l.to_string(),
        None => "person".to_string(),
    };
    format!(
        "{}\t{}\t{}\tunder {}\t{}/{} sessions",
        field(v, "key"),
        field(v, "label"),
        state,
        parent,
        field(v, "live_sessions"),
        field(v, "session_cap")
    )
}

/// The caps line of `carbon seats list`: the workspace's, and a parent's.
fn caps_line(caps: &Value) -> String {
    let mut parts = Vec::new();
    if !caps["seats_max"].is_null() {
        parts.push(format!(
            "seats {} of {}",
            field(caps, "seats_counted"),
            field(caps, "seats_max")
        ));
    }
    if !caps["child_seats_max"].is_null() {
        parts.push(format!(
            "child seats {} of {}",
            field(caps, "child_seats_counted"),
            field(caps, "child_seats_max")
        ));
    }
    parts.join("; ")
}

async fn seats_list_cmd(ctx: &Ctx, a: SeatsListArgs) -> Result<ExitCode> {
    let s = ctx.session().await?;
    let mut args = Map::new();
    if a.include_retired {
        args.insert("include_retired".into(), json!(true));
    }
    if a.children {
        args.insert("children".into(), json!(true));
    }
    put(&mut args, "parent", a.parent.map(|p| json!(p)));
    let v = s.call("seats.list", Value::Object(args)).await?;
    emit(ctx.json, &v, |v| {
        let mut out: Vec<String> = v["seats"]
            .as_array()
            .map(|a| a.iter().map(seat_line).collect())
            .unwrap_or_default();
        if out.is_empty() {
            out.push("no seats".to_string());
        }
        let caps = caps_line(&v["caps"]);
        if !caps.is_empty() {
            out.push(caps);
        }
        out.join("\n")
    });
    ok()
}

async fn seats_get_cmd(ctx: &Ctx, a: SeatsGetArgs) -> Result<ExitCode> {
    let s = ctx.session().await?;
    let v = s.call("seats.get", json!({"seat": a.seat})).await?;
    emit(ctx.json, &v, |v| {
        let seat = &v["seat"];
        let mut out = vec![seat_line(seat)];
        out.push(format!("id\t{}", field(seat, "id")));
        out.push(format!("scope\t{}", field(seat, "scope")));
        if !seat["brief"].is_null() {
            out.push(format!("brief\t{}", output::json(&seat["brief"])));
        }
        out.join("\n")
    });
    ok()
}

/// Whether `s` has the shape of a UUID: 8-4-4-4-12 hexadecimal digits.
fn is_uuid(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() == 36
        && b.iter().enumerate().all(|(i, c)| match i {
            8 | 13 | 18 | 23 => *c == b'-',
            _ => c.is_ascii_hexdigit(),
        })
}

/// The edits of `carbon grounding patch`: one from --old and --new, or the
/// list an --edits file holds.
fn grounding_edits(a: &GroundingPatchArgs) -> Result<Value> {
    const HOW: &str = "pass one edit with --old and --new, or a file of edits with --edits";
    match (&a.old, &a.new, &a.edits) {
        (Some(old), Some(new), None) => {
            let mut edit = Map::new();
            edit.insert("old_string".into(), json!(old));
            edit.insert("new_string".into(), json!(new));
            if a.replace_all {
                edit.insert("replace_all".into(), json!(true));
            }
            Ok(json!([Value::Object(edit)]))
        }
        (None, None, Some(path)) => {
            if a.replace_all {
                bail!(
                    "--replace-all goes with --old; in an --edits file, set replace_all on the edit"
                );
            }
            let bytes = read_input(path)?;
            let v: Value = serde_json::from_slice(&bytes)
                .map_err(|e| anyhow!("--edits holds a JSON list of edits: {e}"))?;
            if !v.is_array() {
                bail!("--edits holds a JSON list of edits, not {}", kind_of(&v));
            }
            Ok(v)
        }
        _ => bail!(HOW),
    }
}

/// What a JSON value is, for an error message.
fn kind_of(v: &Value) -> &'static str {
    match v {
        Value::Null => "null",
        Value::Bool(_) => "a boolean",
        Value::Number(_) => "a number",
        Value::String(_) => "a string",
        Value::Array(_) => "a list",
        Value::Object(_) => "an object",
    }
}

/// `carbon grounding patch`: one call carrying the edits, never the body.
async fn grounding_patch_cmd(ctx: &Ctx, a: GroundingPatchArgs) -> Result<ExitCode> {
    let edits = grounding_edits(&a)?;
    let mut args = Map::new();
    let tool = if a.instance_document {
        "cortex.update_grounding"
    } else {
        let workspace = ctx.workspace()?;
        if !is_uuid(&workspace) {
            bail!(
                "grounding patch needs the workspace's UUID, not its slug: pass --workspace <uuid> (`carbon ground --json` shows it)"
            );
        }
        args.insert("workspaceId".into(), json!(workspace));
        "workspaces.update_grounding"
    };
    args.insert("edits".into(), edits);
    put(
        &mut args,
        "expected_updated_at",
        a.expected_updated_at.map(|t| json!(t)),
    );
    if a.dry_run {
        args.insert("dry_run".into(), json!(true));
    }
    let s = ctx.session().await?;
    let v = s.call(tool, Value::Object(args)).await?;
    emit(ctx.json, &v, output::summary);
    ok()
}

/// A code tree's archive or trash: one call, its answer printed.
async fn tree_lifecycle(
    ctx: &Ctx,
    tool: &str,
    tree: Option<&str>,
    note: Option<String>,
) -> Result<ExitCode> {
    let tree = ctx.tree(tree)?;
    let s = ctx.session().await?;
    let mut args = Map::new();
    args.insert("path_or_id".into(), json!(tree));
    put(&mut args, "note", note.map(|n| json!(n)));
    let v = s.call(tool, Value::Object(args)).await?;
    emit(ctx.json, &v, output::summary);
    ok()
}

/// The arguments `carbon tree fork` sends to trees.fork; the upstream's
/// workspace defaults to `workspace`, the one the call acts in.
fn tree_fork_args(a: &TreeForkArgs, workspace: &str) -> Value {
    let mut args = Map::new();
    args.insert("tree".into(), json!(a.upstream));
    args.insert(
        "upstream_workspace".into(),
        json!(a.upstream_workspace.as_deref().unwrap_or(workspace)),
    );
    put(&mut args, "at", a.cut.as_ref().map(|c| json!(c)));
    put(&mut args, "path", a.into.as_ref().map(|p| json!(p)));
    put(&mut args, "intent", a.intent.as_ref().map(|i| json!(i)));
    put(
        &mut args,
        "idempotency_key",
        a.idempotency_key.as_ref().map(|k| json!(k)),
    );
    Value::Object(args)
}

async fn tree_fork(ctx: &Ctx, a: TreeForkArgs) -> Result<ExitCode> {
    let args = tree_fork_args(&a, &ctx.workspace()?);
    let s = ctx.session().await?;
    let v = s.call("trees.fork", args).await?;
    emit(ctx.json, &v, output::summary);
    ok()
}

/// The arguments `carbon tree sync` sends to trees.sync_from_upstream.
fn tree_sync_args(a: &TreeSyncArgs, tree: &str) -> Value {
    let mut args = Map::new();
    args.insert("tree".into(), json!(tree));
    put(&mut args, "cut", a.cut.as_ref().map(|c| json!(c)));
    put(&mut args, "label", a.label.as_ref().map(|l| json!(l)));
    put(
        &mut args,
        "idempotency_key",
        a.idempotency_key.as_ref().map(|k| json!(k)),
    );
    Value::Object(args)
}

/// What `carbon tree sync` prints: the sync lane, the fork's sync point and
/// the upstream revision it moves to, the cut, and the entries it changes.
fn sync_summary(v: &Value) -> String {
    format!(
        "lane: {}\nfrom_revision_id: {}\nto_revision_id: {}\ncut: {}\nentries_changed: {}\n",
        field(v, "label"),
        field(v, "from_revision_id"),
        field(v, "to_revision_id"),
        field(v, "cut"),
        field(v, "entries_changed"),
    )
}

async fn tree_sync(ctx: &Ctx, a: TreeSyncArgs) -> Result<ExitCode> {
    let tree = ctx.tree(a.tree.as_deref())?;
    let args = tree_sync_args(&a, &tree);
    let s = ctx.session().await?;
    let v = s.call("trees.sync_from_upstream", args).await?;
    emit(ctx.json, &v, sync_summary);
    ok()
}

/// The arguments `carbon clearance request` sends to clearances.request.
fn clearance_request_args(a: &ClearanceRequestArgs) -> Value {
    let mut args = Map::new();
    args.insert("lane".into(), json!(a.lane));
    put(&mut args, "title", a.title.as_ref().map(|t| json!(t)));
    put(
        &mut args,
        "description",
        a.description.as_ref().map(|d| json!(d)),
    );
    if !a.reviewers.is_empty() {
        args.insert("reviewers".into(), json!(a.reviewers));
    }
    if a.upstream {
        args.insert("upstream".into(), json!(true));
    }
    put(
        &mut args,
        "idempotency_key",
        a.idempotency_key.as_ref().map(|k| json!(k)),
    );
    Value::Object(args)
}

async fn clearance_request(ctx: &Ctx, a: ClearanceRequestArgs) -> Result<ExitCode> {
    let s = ctx.session().await?;
    let v = s
        .call("clearances.request", clearance_request_args(&a))
        .await?;
    emit(ctx.json, &v, output::summary);
    ok()
}

async fn ledger_import_cmd(ctx: &Ctx, a: LedgerImportArgs) -> Result<ExitCode> {
    use std::io::BufRead as _;
    let reader: Box<dyn std::io::BufRead> = if a.file.as_os_str() == "-" {
        Box::new(std::io::BufReader::new(std::io::stdin()))
    } else {
        let f = std::fs::File::open(&a.file)
            .with_context(|| format!("cannot read {}", a.file.display()))?;
        Box::new(std::io::BufReader::new(f))
    };
    let s = ctx.session().await?;
    let mut totals = ImportTotals::default();
    let mut batch = String::new();
    let mut in_batch: u32 = 0;
    let mut first_line: u64 = 1;
    let mut next_line: u64 = 1;
    let mut lines = reader.lines();
    loop {
        let line = lines.next().transpose().context("cannot read the file")?;
        let end = line.is_none();
        if let Some(text) = line {
            batch.push_str(&text);
            batch.push('\n');
            in_batch += 1;
            next_line += 1;
        }
        if (end || in_batch >= a.batch) && !batch.trim().is_empty() {
            let mut args = json!({
                "ledger": a.ledger,
                "jsonl": std::mem::take(&mut batch),
                "first_line": first_line,
            });
            if a.dry_run {
                args["dry_run"] = Value::Bool(true);
            }
            let v = s.call("ledgers.import", args).await?;
            if !totals.add(&v) {
                break;
            }
        }
        if end {
            break;
        }
        if in_batch >= a.batch {
            batch.clear();
            in_batch = 0;
            first_line = next_line;
        }
    }
    let out = totals.json(a.dry_run);
    if ctx.json {
        println!("{}", output::json(&out));
    } else {
        let verb = if a.dry_run {
            "would import"
        } else {
            "imported"
        };
        let seqs = match (totals.first_seq, totals.last_seq) {
            (Some(f), Some(l)) => format!(" (seq {f}..{l})"),
            _ => String::new(),
        };
        println!(
            "{} lines: {verb} {}{seqs}, skipped {} already in",
            totals.lines, totals.imported, totals.skipped
        );
        if let Some((line, message)) = &totals.error {
            eprintln!("line {line}: {message}");
            eprintln!(
                "stopped there; nothing from its batch of up to 1,000 lines was written. Fix it and run again: what is in is skipped."
            );
        }
    }
    Ok(if totals.error.is_some() {
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    })
}

/// The arguments `carbon import git` sends to imports.start_git.
fn import_git_args(a: &ImportGitArgs) -> Value {
    let mut args = json!({ "url": a.url });
    if let Some(r) = &a.git_ref {
        args["ref"] = json!(r);
    }
    if let Some(into) = &a.into {
        args["landing"] = json!("tree");
        args["root"] = json!(into);
        args["history"] = json!(a.history);
        if !a.branches.is_empty() {
            args["branches"] = json!(a.branches);
        }
        if a.cut_from_tag {
            args["cut_from_tag"] = json!(true);
        }
    }
    args
}

const IMPORT_TERMINAL: [&str; 4] = ["completed", "completed_with_skips", "failed", "cancelled"];

/// The lines `carbon import git` prints for a finished import.
fn import_summary(v: &Value) -> Vec<String> {
    let n = |x: &Value| x.as_u64().unwrap_or(0);
    let status = v["status"].as_str().unwrap_or("unknown");
    let t = &v["totals"];
    let mut lines = vec![format!(
        "import {}: {status}, {} created, {} skipped, {} failed",
        v["import_id"].as_str().unwrap_or("?"),
        n(&t["created"]),
        n(&t["skipped"]),
        n(&t["failed"]),
    )];
    if let Some(root) = v["root"].as_str() {
        lines.push(format!("tree: {root}"));
    }
    let r = &v["report"];
    let h = &r["history"];
    if h["carried"] == json!(true) {
        lines.push(format!(
            "history: {} of {} commits replayed as changesets ({} unchanged, {} folded into the first), {}..{}",
            n(&h["replayed"]),
            n(&h["commits"]),
            n(&h["unchanged"]),
            n(&h["overCap"]),
            h["firstCommit"].as_str().unwrap_or("?"),
            h["lastCommit"].as_str().unwrap_or("?"),
        ));
    } else if let Some(reason) = h["reason"].as_str() {
        lines.push(format!("history: not carried: {reason}"));
    }
    for b in r["branches"].as_array().into_iter().flatten() {
        let name = b["name"].as_str().unwrap_or("?");
        match (b["lane"].as_str(), b["refused"].as_str()) {
            (Some(lane), _) => lines.push(format!("branch {name}: lane {lane}")),
            (_, Some(why)) => lines.push(format!("branch {name}: not brought in: {why}")),
            _ => {}
        }
    }
    if let Some(tags) = r["tags"].as_array().filter(|t| !t.is_empty()) {
        lines.push(format!("tags: {}", tags.len()));
    }
    match (r["cut"]["name"].as_str(), r["cut"]["refused"].as_str()) {
        (Some(name), _) => lines.push(format!("cut: {name}")),
        (_, Some(why)) => lines.push(format!("cut: none: {why}")),
        _ => {}
    }
    if r["lfs"].is_object() {
        lines.push(format!(
            "lfs: {} fetched, {} missing (pointer kept)",
            n(&r["lfs"]["fetched"]),
            n(&r["lfs"]["missing"])
        ));
    }
    for m in r["submodules"].as_array().into_iter().flatten() {
        lines.push(format!(
            "submodule {} at {}: {}",
            m["path"].as_str().unwrap_or("?"),
            m["commit"].as_str().unwrap_or("?"),
            m["url"].as_str().unwrap_or("no url"),
        ));
    }
    if let Some(e) = v["error"].as_str() {
        lines.push(format!("error: {e}"));
    }
    lines
}

async fn import_git_cmd(ctx: &Ctx, a: ImportGitArgs) -> Result<ExitCode> {
    let s = ctx.session().await?;
    let started = s.call("imports.start_git", import_git_args(&a)).await?;
    let id = started["import_id"]
        .as_str()
        .context("the server answered no import_id")?
        .to_owned();
    let mut v = started;
    if !a.no_wait {
        while !IMPORT_TERMINAL.contains(&v["status"].as_str().unwrap_or("")) {
            tokio::time::sleep(std::time::Duration::from_secs(2)).await;
            v = s
                .call("imports.get", json!({ "import_id": id, "items_limit": 0 }))
                .await?;
        }
    }
    if ctx.json {
        println!("{}", output::json(&v));
    } else if a.no_wait {
        println!("import {id}: {}", v["status"].as_str().unwrap_or("pending"));
    } else {
        for line in import_summary(&v) {
            println!("{line}");
        }
    }
    Ok(
        if v["status"] == json!("failed") || v["status"] == json!("cancelled") {
            ExitCode::FAILURE
        } else {
            ExitCode::SUCCESS
        },
    )
}

async fn call_cmd(ctx: &Ctx, a: CallArgs) -> Result<ExitCode> {
    let raw = match (&a.arguments, &a.args_file) {
        (Some(text), _) => text.clone().into_bytes(),
        (None, Some(file)) => read_input(file)?,
        (None, None) => b"{}".to_vec(),
    };
    let args: Value = serde_json::from_slice(&raw).context("the arguments are not JSON")?;
    let Value::Object(map) = args else {
        bail!("the arguments must be a JSON object");
    };
    let explicit = ctx.workspace.clone().filter(|w| !w.trim().is_empty());
    let workspace = call_workspace(
        explicit.as_deref(),
        ctx.workspace_from_cli,
        map.get("workspace").and_then(Value::as_str),
        ctx.settings.workspace.as_deref(),
    )?;
    let client = ctx.client().await?;
    let schema = client
        .list_tools()
        .await?
        .iter()
        .find(|t| t.name == a.tool || t.name == a.tool.replace('.', "_"))
        .and_then(|t| t.input_schema.clone());
    let args = call_arguments(map, schema.as_ref(), workspace, ctx.instance())?;
    if let Some(w) = args.get("workspace").and_then(Value::as_str) {
        note_workspace(w);
    }
    let v = client.call_tool(&a.tool, Value::Object(args)).await?;
    println!("{}", output::json(&v));
    ok()
}

/// The workspace a `carbon call` acts in: the one its arguments name, else
/// an explicit `--workspace` or `CARBON_WORKSPACE`, else the profile's. An
/// explicit one that differs from the arguments' is refused, naming both;
/// the profile's never conflicts.
fn call_workspace(
    explicit: Option<&str>,
    explicit_from_cli: bool,
    given: Option<&str>,
    profile: Option<&str>,
) -> Result<Option<String>> {
    if let (Some(w), Some(g)) = (explicit, given) {
        if w != g {
            let source = if explicit_from_cli {
                "--workspace"
            } else {
                "CARBON_WORKSPACE"
            };
            bail!(
                "{source} names workspace {w}, but the arguments name workspace {g}; name one workspace, or the same in both"
            );
        }
    }
    Ok(given.or(explicit).or(profile).map(str::to_owned))
}

/// The arguments a `carbon call` sends: exactly those given, with
/// `workspace` and `instance` added only where the tool's schema declares
/// them and the arguments lack them. A tool that declares `workspace` with
/// none known is refused before any call, since carbon never uses the
/// token's shared current-workspace pointer.
fn call_arguments(
    mut args: Map<String, Value>,
    schema: Option<&Value>,
    workspace: Option<String>,
    instance: Option<String>,
) -> Result<Map<String, Value>> {
    let declares = |key: &str| {
        schema
            .and_then(|s| s.get("properties"))
            .and_then(Value::as_object)
            .is_some_and(|p| p.contains_key(key))
    };
    if declares("workspace") && !args.contains_key("workspace") {
        let Some(w) = workspace else {
            bail!(
                "no workspace: pass --workspace <uuid|slug>, set CARBON_WORKSPACE, name it in the arguments, or run `carbon config set workspace <uuid>`; carbon never uses the token's shared current-workspace pointer"
            );
        };
        args.insert("workspace".into(), Value::String(w));
    }
    if declares("instance") && !args.contains_key("instance") {
        if let Some(i) = instance {
            args.insert("instance".into(), Value::String(i));
        }
    }
    Ok(args)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(args: &[&str]) -> (Cli, ArgMatches) {
        let m = Cli::command().try_get_matches_from(args).unwrap();
        (Cli::from_arg_matches(&m).unwrap(), m)
    }

    // ITEM-955: `carbon call` acts where its arguments say. The profile's
    // workspace gives way to them; only an explicit --workspace or
    // CARBON_WORKSPACE that names another is refused, naming both.
    #[test]
    fn a_call_acts_in_the_workspace_its_arguments_name_over_the_profiles() {
        assert_eq!(
            call_workspace(None, false, Some("b"), Some("a")).unwrap(),
            Some("b".to_string())
        );
        assert_eq!(
            call_workspace(Some("b"), true, Some("b"), Some("a")).unwrap(),
            Some("b".to_string())
        );
        assert_eq!(
            call_workspace(None, false, None, Some("a")).unwrap(),
            Some("a".to_string())
        );
        assert_eq!(call_workspace(None, false, None, None).unwrap(), None);
    }

    #[test]
    fn an_explicit_workspace_that_differs_from_the_arguments_is_refused_naming_both() {
        assert_eq!(
            call_workspace(Some("a"), true, Some("b"), None)
                .unwrap_err()
                .to_string(),
            "--workspace names workspace a, but the arguments name workspace b; name one workspace, or the same in both"
        );
        assert_eq!(
            call_workspace(Some("a"), false, Some("b"), None)
                .unwrap_err()
                .to_string(),
            "CARBON_WORKSPACE names workspace a, but the arguments name workspace b; name one workspace, or the same in both"
        );
    }

    // ITEM-955: `carbon call` sends exactly the arguments given, adding
    // `workspace` (and `instance`) only where the tool declares it and the
    // arguments lack it.
    #[test]
    fn a_call_sends_its_arguments_as_given_to_a_tool_that_declares_no_workspace() {
        let schema = json!({"type": "object", "properties": {"workspaceId": {"type": "string"}}});
        let args = json!({"workspaceId": "x", "body_md": "y"});
        let Value::Object(map) = args.clone() else {
            unreachable!()
        };
        let sent = call_arguments(
            map,
            Some(&schema),
            Some("a".to_string()),
            Some("main".to_string()),
        )
        .unwrap();
        assert_eq!(Value::Object(sent), args);
    }

    #[test]
    fn a_call_adds_the_workspace_and_instance_a_tool_declares_and_refuses_with_none_known() {
        let schema = json!({"type": "object", "properties": {
            "label": {"type": "string"},
            "workspace": {"type": "string"},
            "instance": {"type": "string"},
        }});
        let Value::Object(map) = json!({"label": "l"}) else {
            unreachable!()
        };
        let sent = call_arguments(
            map.clone(),
            Some(&schema),
            Some("a".to_string()),
            Some("main".to_string()),
        )
        .unwrap();
        assert_eq!(
            Value::Object(sent),
            json!({"label": "l", "workspace": "a", "instance": "main"})
        );
        let Value::Object(named) = json!({"label": "l", "workspace": "b"}) else {
            unreachable!()
        };
        let sent = call_arguments(named, Some(&schema), Some("b".to_string()), None).unwrap();
        assert_eq!(Value::Object(sent), json!({"label": "l", "workspace": "b"}));
        let e = call_arguments(map, Some(&schema), None, None)
            .unwrap_err()
            .to_string();
        assert!(e.starts_with("no workspace:"), "{e}");
    }

    #[test]
    fn import_git_parses_and_maps_to_the_tool() {
        let (cli, _) = parse(&[
            "carbon",
            "import",
            "git",
            "https://gitlab.com/o/r.git",
            "--into",
            "scratch/r",
            "--history",
            "--branch",
            "dev",
            "--branch",
            "next",
            "--cut-from-tag",
            "--ref",
            "main",
        ]);
        let Command::Import {
            cmd: ImportCmd::Git(a),
        } = cli.command
        else {
            panic!("not import git");
        };
        assert_eq!(
            import_git_args(&a),
            json!({
                "url": "https://gitlab.com/o/r.git",
                "ref": "main",
                "landing": "tree",
                "root": "scratch/r",
                "history": true,
                "branches": ["dev", "next"],
                "cut_from_tag": true,
            })
        );
    }

    #[test]
    fn import_git_takes_the_tip_alone_without_history_and_entities_without_into() {
        let (cli, _) = parse(&["carbon", "import", "git", "git://h/r", "--into", "t"]);
        let Command::Import {
            cmd: ImportCmd::Git(a),
        } = cli.command
        else {
            panic!("not import git");
        };
        assert_eq!(
            import_git_args(&a),
            json!({"url": "git://h/r", "landing": "tree", "root": "t", "history": false})
        );
        let (cli, _) = parse(&["carbon", "import", "git", "git://h/r"]);
        let Command::Import {
            cmd: ImportCmd::Git(a),
        } = cli.command
        else {
            panic!("not import git");
        };
        assert_eq!(import_git_args(&a), json!({"url": "git://h/r"}));
    }

    #[test]
    fn import_git_history_needs_a_tree() {
        for args in [
            vec!["carbon", "import", "git", "u", "--history"],
            vec![
                "carbon", "import", "git", "u", "--into", "t", "--branch", "b",
            ],
        ] {
            assert!(
                Cli::command().try_get_matches_from(&args).is_err(),
                "{args:?}"
            );
        }
    }

    #[test]
    fn import_summary_names_the_history_and_the_rest() {
        let lines = import_summary(&json!({
            "import_id": "i-1",
            "status": "completed_with_skips",
            "root": "scratch/r",
            "totals": {"created": 12, "skipped": 1, "failed": 0},
            "report": {
                "history": {"carried": true, "commits": 9, "replayed": 8, "unchanged": 1,
                            "overCap": 0, "firstCommit": "aaa", "lastCommit": "bbb"},
                "branches": [{"name": "dev", "lane": "import/dev", "commit": "c"},
                             {"name": "gone", "refused": "No such branch."}],
                "tags": [{"name": "v1", "commit": "bbb"}],
                "cut": {"name": "v1", "snapshotId": "s"},
                "lfs": {"fetched": 2, "missing": 1},
                "submodules": [{"path": "vendor/lib", "commit": "ddd", "url": "https://h/lib.git"}],
            },
            "error": null,
        }));
        assert_eq!(
            lines,
            vec![
                "import i-1: completed_with_skips, 12 created, 1 skipped, 0 failed",
                "tree: scratch/r",
                "history: 8 of 9 commits replayed as changesets (1 unchanged, 0 folded into the first), aaa..bbb",
                "branch dev: lane import/dev",
                "branch gone: not brought in: No such branch.",
                "tags: 1",
                "cut: v1",
                "lfs: 2 fetched, 1 missing (pointer kept)",
                "submodule vendor/lib at ddd: https://h/lib.git",
            ]
        );
        let failed = import_summary(&json!({
            "import_id": "i-2", "status": "failed", "totals": {"created": 0, "skipped": 0, "failed": 0},
            "report": {"history": {"carried": false, "reason": "A tree landing on a lane takes the tip."}},
            "error": "The host refused the clone.", "root": null,
        }));
        assert_eq!(
            failed[1],
            "history: not carried: A tree landing on a lane takes the tip."
        );
        assert_eq!(failed[2], "error: The host refused the clone.");
    }

    #[test]
    fn ledger_import_parses() {
        let (cli, _) = parse(&["carbon", "ledger", "import", "ops/log", "-", "--dry-run"]);
        match cli.command {
            Command::Ledger {
                cmd: LedgerCmd::Import(a),
            } => {
                assert_eq!(a.ledger, "ops/log");
                assert_eq!(a.file, PathBuf::from("-"));
                assert!(a.dry_run);
                assert_eq!(a.batch, 1000);
            }
            other => panic!("parsed {other:?}"),
        }
        assert!(
            Cli::command()
                .try_get_matches_from(["carbon", "ledger", "import", "l", "f", "--batch", "0"])
                .is_err()
        );
    }

    #[test]
    fn import_totals_fold_batches_and_stop_at_an_error() {
        let mut t = ImportTotals::default();
        assert!(t.add(&json!({"lines": 3, "imported": 2, "skipped_count": 1, "first_seq": 5, "last_seq": 6, "error": null})));
        assert!(!t.add(&json!({"lines": 4, "imported": 1, "skipped_count": 0, "first_seq": 7, "last_seq": 7, "error": {"line": 9, "message": "bad kind"}})));
        assert_eq!(
            t,
            ImportTotals {
                lines: 7,
                imported: 3,
                skipped: 1,
                first_seq: Some(5),
                last_seq: Some(7),
                error: Some((9, "bad kind".into())),
            }
        );
        assert_eq!(t.json(false)["ok"], json!(false));
    }

    #[test]
    fn clap_definition_is_valid() {
        Cli::command().debug_assert();
    }

    #[test]
    fn version_line_names_the_mcp_api() {
        assert_eq!(
            VERSION_LINE,
            format!(
                "{} (Carbon MCP API {})",
                env!("CARGO_PKG_VERSION"),
                mcp::MCP_API_VERSION
            )
        );
    }

    #[test]
    fn patch_ops_keep_command_line_order() {
        let (_, m) = parse(&[
            "carbon",
            "patch",
            "--lane",
            "l",
            "--intent",
            "i",
            "--remove",
            "a",
            "--move",
            "c=d",
            "--replace",
            "e",
            "--old",
            "x",
            "--new",
            "-y",
            "--remove",
            "z",
        ]);
        let pm = m.subcommand_matches("patch").unwrap();
        let ops = patch::ops_from_matches(pm).unwrap();
        assert_eq!(
            ops,
            vec![
                patch::PlannedOp::Remove { path: "a".into() },
                patch::PlannedOp::Move {
                    from: "c".into(),
                    to: "d".into()
                },
                patch::PlannedOp::Replace {
                    path: "e".into(),
                    old: "x".into(),
                    new: "-y".into()
                },
                patch::PlannedOp::Remove { path: "z".into() },
            ]
        );
    }

    #[test]
    fn call_accepts_the_adr_form() {
        let (cli, _) = parse(&[
            "carbon",
            "call",
            "trees.get",
            "--json",
            "{\"path_or_id\":\"x\"}",
        ]);
        assert!(cli.json);
        match cli.command {
            Command::Call(a) => assert_eq!(a.arguments.as_deref(), Some("{\"path_or_id\":\"x\"}")),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn at_is_one_of() {
        assert!(
            Cli::command()
                .try_get_matches_from(["carbon", "materialize", "d", "--lane", "a", "--cut", "b"])
                .is_err()
        );
    }

    #[test]
    fn a_token_is_never_an_argument() {
        assert!(
            Cli::command()
                .try_get_matches_from(["carbon", "--token", "x", "ground"])
                .is_err()
        );
    }

    /// The matches of `carbon <group> <cmd>`, parsed from `args`.
    fn sub(args: &[&str], group: &str, cmd: &str) -> ArgMatches {
        let m = Cli::command().try_get_matches_from(args).unwrap();
        m.subcommand_matches(group)
            .and_then(|g| g.subcommand_matches(cmd))
            .unwrap_or_else(|| panic!("not {group} {cmd}"))
            .clone()
    }

    fn one(m: &ArgMatches, id: &str) -> Option<String> {
        m.get_one::<String>(id).cloned()
    }

    #[test]
    fn tree_fork_takes_the_upstream_its_workspace_a_cut_a_path_and_a_key() {
        let f = sub(
            &[
                "carbon",
                "tree",
                "fork",
                "repos/carbon-cli",
                "--upstream-workspace",
                "carbon-scm",
                "--cut",
                "v1.9.0",
                "--into",
                "forks/carbon-cli",
                "--intent",
                "Fork the CLI",
                "--idempotency-key",
                "k-1",
            ],
            "tree",
            "fork",
        );
        assert_eq!(one(&f, "upstream").as_deref(), Some("repos/carbon-cli"));
        assert_eq!(one(&f, "upstream_workspace").as_deref(), Some("carbon-scm"));
        assert_eq!(one(&f, "cut").as_deref(), Some("v1.9.0"));
        assert_eq!(one(&f, "into").as_deref(), Some("forks/carbon-cli"));
        assert_eq!(one(&f, "intent").as_deref(), Some("Fork the CLI"));
        assert_eq!(one(&f, "idempotency_key").as_deref(), Some("k-1"));
        let bare = sub(&["carbon", "tree", "fork", "repos/app"], "tree", "fork");
        assert_eq!(one(&bare, "upstream_workspace"), None);
        assert_eq!(one(&bare, "cut"), None);
        assert_eq!(one(&bare, "into"), None);
        assert!(
            Cli::command()
                .try_get_matches_from(["carbon", "tree", "fork"])
                .is_err(),
            "the upstream is required"
        );
    }

    #[test]
    fn tree_sync_takes_the_fork_a_cut_a_label_and_a_key() {
        let s = sub(
            &[
                "carbon",
                "tree",
                "sync",
                "forks/app",
                "--cut",
                "v2",
                "--label",
                "sync/v2",
                "--idempotency-key",
                "k-2",
            ],
            "tree",
            "sync",
        );
        assert_eq!(one(&s, "tree").as_deref(), Some("forks/app"));
        assert_eq!(one(&s, "cut").as_deref(), Some("v2"));
        assert_eq!(one(&s, "label").as_deref(), Some("sync/v2"));
        assert_eq!(one(&s, "idempotency_key").as_deref(), Some("k-2"));
        let bare = sub(&["carbon", "tree", "sync"], "tree", "sync");
        assert_eq!(one(&bare, "tree"), None, "the fork defaults to --tree");
    }

    #[test]
    fn clearance_request_needs_a_title_unless_it_goes_upstream() {
        let r = sub(
            &[
                "carbon",
                "clearance",
                "request",
                "fix/x",
                "--title",
                "Fix x",
                "--description",
                "Why",
                "--reviewer",
                "u-1",
                "--reviewer",
                "u-2",
                "--idempotency-key",
                "k-3",
            ],
            "clearance",
            "request",
        );
        assert_eq!(one(&r, "lane").as_deref(), Some("fix/x"));
        assert_eq!(one(&r, "title").as_deref(), Some("Fix x"));
        assert_eq!(one(&r, "description").as_deref(), Some("Why"));
        let reviewers: Vec<&String> = r.get_many::<String>("reviewers").unwrap().collect();
        assert_eq!(reviewers, ["u-1", "u-2"]);
        assert!(!r.get_flag("upstream"));
        let up = sub(
            &["carbon", "clearance", "request", "fix/x", "--upstream"],
            "clearance",
            "request",
        );
        assert!(up.get_flag("upstream"));
        assert_eq!(one(&up, "title"), None);
        assert!(
            Cli::command()
                .try_get_matches_from(["carbon", "clearance", "request", "fix/x"])
                .is_err(),
            "a request on its own lane needs a title"
        );
    }
}
