# carbon

**The open-source command-line client for [Carbon SCM](https://carbon-scm.com).**

> The commit is a call. The record is the store. Git is a phenotype.

`carbon` speaks to any Carbon SCM server — a self-hosted Carbon SCM core, or
[Carbon Forge](https://carbonforge.dev) — over the same MCP tool surface agents
use. Every command is one call, or a short fixed sequence of calls, against the
record. There is no `clone`, `checkout`, `status`, `add`, `commit`, `pull` or
`push` of a local tree, and `carbon` keeps no tracking metadata in any
directory:

- **Reads go to the record**: `carbon tree get`, `carbon tree grep`, `carbon lane diff`, `carbon blob get`.
- **Writes are explicit operations with an intent**, stored on a lane:
  `carbon patch --lane <label> --intent "<why>" --upsert src/a.rs=@a.rs`.
  A patch is never a diff computed from a directory; a file named after `@` is
  content you chose to send, not a working copy being synced.
- **Materialize writes a disposable build input**: every entry is checked
  against its SHA-256 and the whole answer against its `manifest_sha256`
  before anything is placed, and nothing it writes is ever read back.

This is the Apache-2.0 tier of Carbon SCM (ADR-0001 D2): client SDKs, the CLI
and MCP adapters. The decisions behind it are ADR-0002 (*The Open-Source Carbon
SCM CLI*) and ADR-0003 (*The CLI's Code Tree, GitHub Archive and Releases*) in
the `carbon-scm` workspace.

## The GitHub repository is a read-only mirror

The source of record is the code tree `repos/carbon-cli` in Carbon SCM. The
GitHub repository [`100monkeys-ai/carbon-cli`](https://github.com/100monkeys-ai/carbon-cli)
is its rendered phenotype: each cut pushes `main` (fast-forward) and a tag
`nn/<cut>`, and every commit carries `Carbon-Changeset`, `Carbon-Tree-Revision`,
`Carbon-Seal` and `Carbon-Manifest` trailers that `carbon seal verify` checks.
Nobody commits to it directly. **Do not open pull requests there**; see
[CONTRIBUTING.md](CONTRIBUTING.md). Issues are welcome.

## Install

Download a binary for your platform from
[GitHub Releases](https://github.com/100monkeys-ai/carbon-cli/releases):
Linux x86_64 and aarch64 (static, musl), macOS universal, Windows x86_64. Each
release lists SHA-256 checksums in `SHA256SUMS`:

```sh
curl -LO https://github.com/100monkeys-ai/carbon-cli/releases/download/nn/v1.0.0/carbon-1.0.0-x86_64-unknown-linux-musl.tar.gz
curl -LO https://github.com/100monkeys-ai/carbon-cli/releases/download/nn/v1.0.0/SHA256SUMS
sha256sum --ignore-missing -c SHA256SUMS
tar xzf carbon-1.0.0-x86_64-unknown-linux-musl.tar.gz && install carbon ~/.local/bin/
```

Or build from source with Rust 1.85 or later: `cargo install --locked --path .`
on a materialized copy of the tree.

## Versioning

`carbon`'s version is a semantic version **in lockstep with the Carbon MCP
API**: carbon `X.Y.Z` is the client for Carbon MCP API `X.Y.Z`.
`carbon --version` prints both:

```text
carbon 1.0.0 (Carbon MCP API 1.0.0)
```

After `initialize`, `carbon` reads the server's `serverInfo.version` and
compares it with its own:

| Server advertises | What carbon does |
| --- | --- |
| the same version | proceeds |
| same MAJOR, newer MINOR/PATCH | warns once on stderr (*upgrade from GitHub Releases*) and proceeds |
| same MAJOR, older | warns once and proceeds; typed commands still check the server's `tools/list` |
| another MAJOR | refuses, unless `--ignore-version` |
| no semantic version (e.g. a git SHA) | warns once that the server does not advertise a Carbon MCP API version, and proceeds |

"Once" means once per server and advertised version, not once per command:
carbon remembers the notices it has shown in `<user cache dir>/carbon/version-notices`
(or `$CARBON_CACHE_DIR`), and `--debug` always shows them.

`carbon version --server` (with no value, the configured server; or
`--server <url>`) and `carbon auth status --check` show both versions.

Binaries come only from GitHub Releases. A release is a Carbon cut named
`vX.Y.Z`: the cut pushes the tag `nn/vX.Y.Z` to the mirror, and the mirror's
release workflow builds the binaries, attaches them with SHA-256 checksums,
and fails if the tag's version is not the version in `Cargo.toml`.

## Authenticate

A token is never accepted as a command-line argument, never printed, and never
written to a plain file by `carbon` (ADR-0002 D4). It comes from, in order:

1. `--token-stdin`: the first line of stdin (`printf '%s\n' "$TOKEN" | carbon --token-stdin ...`);
2. `CARBON_TOKEN`;
3. the OS keychain, after `carbon auth login` (Secret Service on Linux, Keychain
   on macOS, Credential Manager on Windows), one entry per server URL.

```sh
carbon auth login          # paste an API token; input is hidden; checked against the server
carbon auth status --check # where the token comes from (never the token), and both versions
carbon auth logout
```

`auth login` stores a pasted API token. The server's OAuth flow is **not yet
implemented** (planned). In CI use `CARBON_TOKEN` with narrowly scoped tokens: a
read-only token for `materialize`, a lane-scoped token for writes.

A token works only at the server that issued it. On Carbon Forge, a token
scoped to an instance needs that instance's endpoint
(`carbon config set server <instance>.carbonforge.dev`); an apex token works at
the default `https://carbonforge.dev/api/mcp`.

To give the token to another program, for example a build script that reads
the record, run it under `carbon exec`. The child gets `CARBON_TOKEN`,
`CARBON_SERVER`, `CARBON_WORKSPACE` and `CARBON_INSTANCE`, and carbon prints
none of them:

```sh
carbon exec -- npm run sync-spec
```

Set
`CARBON_KEYRING=off` where no keychain exists. `--debug` prints every request
and response with `Authorization` redacted.

## Configure

```sh
carbon config set workspace 9cdb44d4-8f08-4972-9482-2f1b895ee432
carbon config set server https://carbon.example.com/api/mcp   # self-hosted core
carbon config set server acme.carbonforge.dev                 # a bare host means https://<host>/api/mcp
carbon config show
```

The config file (`<user config dir>/carbon/config.toml`, or `CARBON_CONFIG`)
holds `server`, `workspace` and `instance` defaults only. A file holding a
`token` key is refused.

**The workspace is explicit on every call** (ADR-0002 D3): `--workspace`, then
`CARBON_WORKSPACE`, then the config default. `carbon` passes `workspace` on
every tool call and never calls `me.set_current_workspace`, whose pointer
every session on a token shares. With no workspace, a command is refused before
any request is sent.

| Flag | Environment | Meaning |
| --- | --- | --- |
| `--server <url\|host>` | `CARBON_SERVER` | MCP endpoint; a bare host means `https://<host>/api/mcp`; default `https://carbonforge.dev/api/mcp` |
| `-w, --workspace <uuid\|slug>` | `CARBON_WORKSPACE` | the workspace every call acts in |
| `--instance <slug\|uuid>` | `CARBON_INSTANCE` | instance to resolve a workspace slug in (apex tokens) |
| `-t, --tree <path\|uuid>` | `CARBON_TREE` | the code tree for tree, materialize, patch and archive commands |
| `--token-stdin` | `CARBON_TOKEN` | the token (see above) |
| `--json` | | JSON output, for every command |
| `--debug` | | print requests and responses to stderr, credentials redacted |
| `--ignore-version` | | proceed against another major Carbon MCP API version |

## Commands

Every command prints human-readable output by default and JSON with `--json`.
Exit status: `0` success, `1` error, `2` usage, `3` a verification failed (a
digest, manifest, seal, signature, or an archive in conflict).

| Command | Tool | What it does |
| --- | --- | --- |
| `carbon auth login\|logout\|status [--check]` | | store, remove or inspect the token |
| `carbon config show\|path\|set\|unset` | | per-user defaults |
| `carbon version [--server]` | `initialize` | this client's version; with `--server`, the server's |
| `carbon ground` | `cortex.ground` | orientation for the workspace |
| `carbon tools` | `tools/list` | every tool the server offers |
| `carbon tree get [TREE] [--lane\|--revision\|--cut\|--snapshot] [--prefix] [--all]` | `trees.get` | a tree's revision and entries |
| `carbon tree grep <literal> \| --regex <re> [--glob] [-C n]` | `trees.grep` | search a tree's text |
| `carbon materialize <dir> [--lane\|--revision\|--cut\|--snapshot] [--replace]` (also `tree materialize`) | `trees.materialize` | verified, disposable build input |
| `carbon blob get <sha256> [-o file]` | `blobs.get` | a blob's bytes, verified |
| `carbon patch --lane <l> --intent <why> [ops] [--dry-run] [--expected-revision n]` | `trees.apply_patch` | change a tree on a lane |
| `carbon lane list [--status open\|landed\|merged\|abandoned\|all]` | `lanes.list` | the workspace's lanes, newest first |
| `carbon lane create\|get\|diff\|conflicts\|approve\|land\|abandon` | `lanes.*` | lanes |
| `carbon cut [<name>]` | `snapshots.cut` | a sealed snapshot of the workspace; a cut never moves |
| `carbon cut notes --to <cut> [--from <cut>]` / `carbon cut list` | `cuts.notes` / `cuts.list` | notes from changeset intents; the cuts |
| `carbon archive render\|push\|verify\|deploy-status` | `archives.*` | the git phenotype |
| `carbon archive publish --cut <cut> [TREE...] [--wait]` | `archives.render` + `archives.push` | render a cut and push it, for each tree |
| `carbon archive push --wait` / `deploy-status --wait` | `archives.deploy_status` | follow the cut's Actions runs until they finish |
| `carbon seal verify ...` | (offline) | digests, trailers, seals and signatures, no network |
| `carbon call <tool> '<json>'` | any | any tool the server offers |
| `carbon exec -- <command> [args...]` | | run a command with the token, server and workspace in its environment; its exit code passes through |

Typed commands check the server's `tools/list` before calling: the server's
schema, not this binary, is authoritative, and a tool the server does not offer
is a clear error. `carbon call` reaches every tool, so the CLI never lags the
protocol; the ADR's form `carbon call trees.get --json '{"path_or_id":"repos/x"}'`
works as written (`workspace` is added when absent, and an argument naming
another workspace is refused).

### Patch operations

```sh
carbon patch -t repos/carbon-cli --lane fix/typo --intent "fix: a typo in the help" \
  --replace src/cli.rs --old "teh record" --new "the record" \
  --upsert docs/notes.md=@./notes.md \
  --upsert bin/tool=@./tool --mode bin/tool=100755 \
  --move old/name.rs=new/name.rs \
  --remove stale.txt \
  --dry-run
```

Operations run in the order given; `--replace`, `--old` and `--new` pair up by
position. Text is sent inline; binary content is first stored with
`blobs.put` (at most 4 MiB per upsert). `--ops ops.json` takes
`trees.apply_patch`'s own operation objects instead. `--lane` and `--intent`
are required: every change is a call on a lane.

### Materialize

```sh
export CARBON_WORKSPACE=<uuid> CARBON_TREE=repos/carbon-scm-site
carbon materialize --cut v1 ./build --json > build.receipt.json && (cd build && npm ci && npm run build)
```

`materialize` pages through `trees.materialize`, downloads each signed URL
(without the bearer token, which only ever goes to the MCP endpoint), checks
each entry's SHA-256 and size, and recomputes the manifest digest. Files keep
their mode (`100755` executable); a `120000` entry becomes a symlink to its
target (written last); a `160000` submodule link is skipped with a note unless
`--recurse`. It stages next to `<dir>` and places the result only when all of
it verified; on any mismatch nothing is placed and the exit status is `3`. A
non-empty `<dir>` is refused unless `--replace`. It writes no marker file:
`--json` prints a receipt (the record's entries, without URLs) you may keep
anywhere you like.

### Offline verification

`carbon seal verify` needs no network and no token:

```sh
# A materialized directory against its receipt (or a saved trees.get answer):
carbon seal verify ./build --manifest-file build.receipt.json
# ... or against a manifest digest:
carbon seal verify ./build --manifest 587393e8...
# A rendered git commit's trailers against the checkout (the mirror's CI does this):
git cat-file commit HEAD > /tmp/commit && carbon seal verify . --commit /tmp/commit
# A seal's bytes, hash and Ed25519 signature:
carbon seal verify --seal-file seal.json --public-key <hex|base64>
```

What it checks, per the specification's chapter 2 (*Content addressing and the
seal*) and chapter 7 (*The git archive*), whose test vectors run in this
crate's test suite:

- blob hashes (R2.4), the canonical manifest text and its digest (R2.7–R2.9);
- a commit's object id, its four `Carbon-*` trailers, `Carbon-Manifest` against
  the directory's manifest digest, and its `tree` against the directory's git
  tree id (R7.1–R7.6);
- a revision (`nn-seal/1`, `nn-seal/2`), changeset or snapshot seal's canonical
  bytes and seal hash (R2.1, R2.11, R2.12, R2.20, R2.21, R2.23), a tree seal's
  `content_hash` against the manifest, `Carbon-Seal` against the seal hash, and
  an Ed25519 signature over the seal bytes with the key id rule (R2.18).

What it does **not** verify yet, and says so in its output:

- the signing key itself: `carbon` ships no public key and fetches none, so a
  signature is verified only against a `--public-key` you obtained out of band;
- `Carbon-Seal` without the revision's seal fields: offline, the CLI holds no
  record to rebuild them from (pass `--seal-file`);
- a whole revision chain (R2.24–R2.27): that walks the record, so use
  `carbon call chain.verify` against the server;
- `.carbon/perspective.json`'s seal: not yet specified for clients; the file is
  checked as an ordinary file;
- submodule content (`160000`), which is not on disk to check.

`carbon archive verify` asks the server to re-render the archive from empty and
compare it with its caches (`archives.verify`); it exits `3` on a conflict.

## Shipping a change, start to finish

Publishing is explicit (spec chapter 7): a land does not cut, a cut does not
render, and a render does not push. Each step below is one command:

```sh
carbon lane create feat/x
carbon patch -t repos/app --lane feat/x --intent "feat: ..." --upsert src/a.rs=@src/a.rs
carbon materialize -t repos/app --lane feat/x /tmp/app && (cd /tmp/app && make test)
carbon lane land feat/x --intent "feat: ..."
carbon cut release-42
carbon archive publish --cut release-42 --wait repos/app repos/site
```

`archive publish` renders the cut for each tree (main moves fast-forward and
the tree gets the tag `nn/<cut>`), queues each push, and with `--wait` follows
every tree's GitHub Actions runs until they finish. It prints each run's
change of state as it happens, then one table per tree, and exits 1 if any
run failed (with the run's URL), if a cut shows no runs within
`--no-runs-grace` (default 3m), or if `--timeout` (default 30m) passes.
`--interval` sets how often it reads (default 5s). `archive push --wait` does
the same for a push already rendered. `archive deploy-status [--cut c] [--wait]`
only reads, and without `--cut` it picks the newest cut rendered for the tree.
With `--json`, the watch prints `{"deploys": [...], "success": bool}`.

## Building on a lane in CI

ADR-0003 D4's lane check, with a read-only, lane-scoped token:

```sh
carbon materialize --lane cli/initial ./src-tree
cd src-tree && cargo fmt --check && cargo clippy --all-targets -- -D warnings && cargo test
carbon lane approve cli/initial --note "ci: fmt, clippy, test on <manifest_sha256>"
```

## Licence

Apache License 2.0; see [LICENSE](LICENSE) and [NOTICE](NOTICE).
