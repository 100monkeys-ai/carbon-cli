---
title: The carbon CLI
description: The open-source command-line client for any Carbon SCM server, over the same MCP tool surface agents use.
---

> The commit is a call. The record is the store. Git is a phenotype.

`carbon` speaks to any Carbon SCM server — today [Carbon Forge](https://carbonforge.dev),
or any server that implements the specification — over the same MCP tool surface agents
use. Every command is one call, or a short fixed sequence of calls, against the
record. There is no `clone`, `checkout`, `status`, `add`, `commit`, `pull` or
`push` of a local tree, and `carbon` keeps no tracking metadata in any
directory:

- **Reads go to the record**: `carbon tree get`, `carbon tree grep`, `carbon lane diff`, `carbon blob get`.
- **Writes are explicit operations with an intent**, stored on a lane:
  `carbon patch --lane <label> --intent "<why>" --replace src/a.rs --old "<text>" --new "<text>"`
  edits a file in place, and `--upsert src/b.rs=@b.rs` creates one. A patch
  is never a diff computed from a directory, and a file is never edited by
  uploading an edited copy: replacing the whole text of a file the tree holds
  needs `--replaces generated|vendored|rewrite` (carbon-scm ADR-0017).
- **Materialize writes a disposable build input**, for reading, building and
  testing: every entry is checked against its SHA-256 and the whole answer
  against its `manifest_sha256` before anything is placed, and nothing it
  writes is ever read back or uploaded.

`carbon` is the Apache-2.0 tier of Carbon SCM: client SDKs, the CLI and MCP
adapters. It is a single static binary for Linux, macOS and Windows, built from
the code tree `repos/carbon-cli` in the `carbon-scm` workspace and mirrored,
read-only, to [github.com/100monkeys-ai/carbon-cli](https://github.com/100monkeys-ai/carbon-cli).

## A first session

```sh
carbon auth login                                   # sign in through your browser
carbon config set server acme.example.com           # only for a server other than Carbon Forge
carbon config set workspace <workspace-uuid>
# or, one profile per agent: its own server, workspace and sign-in
#   carbon -w <workspace-uuid> config profiles create agent-a --activate && carbon auth login
carbon version --server                             # both Carbon MCP API versions
carbon tree get -t repos/app                        # read the record
carbon lane create fix/typo
carbon patch -t repos/app --lane fix/typo --intent "fix: a typo" \
  --replace README.md --old "teh" --new "the"
carbon lane diff fix/typo
carbon lane review fix/typo                         # what moved under the lane, and why
carbon lane land fix/typo --intent "fix: a typo"
```

## Commands at a glance

| Command | Tool | What it does |
| --- | --- | --- |
| `carbon auth login\|logout\|status [--check]` | | store, remove or inspect the chosen profile's sign-in |
| `carbon auth list` | | every profile and how it is signed in, never a token |
| `carbon config show\|path\|set\|unset` | | the chosen profile's server, workspace and instance |
| `carbon config profiles list\|create\|activate\|delete` | | the profiles, one per agent |
| `carbon version [--server]` | `initialize` | this client's version; with `--server`, the server's |
| `carbon tools` | `tools/list` | every tool the server offers |
| `carbon tree get [TREE] [--lane\|--revision\|--cut\|--snapshot\|--release] [--prefix] [--all]` | `trees.get` | a tree's revision and entries |
| `carbon tree grep <literal> \| --regex <re> [--glob] [-C n]` | `trees.grep` | search a tree's text |
| `carbon tree fork <upstream> [--upstream-workspace <ws>] [--cut <cut>] [--into <path>]` | `trees.fork` | a tree in this workspace from one you read, at its current revision or a cut |
| `carbon tree sync [TREE] [--cut <cut>] [--label <l>]` | `trees.sync_from_upstream` | an upstream cut into a fork, as a new lane that meets the fork's own changes as conflicts |
| `carbon materialize <dir> [--lane\|--revision\|--cut\|--snapshot\|--release] [--replace]` (also `tree materialize`) | `trees.materialize` | verified, disposable build input |
| `carbon blob get <sha256> [-o file]` | `blobs.get` | a blob's bytes, verified |
| `carbon patch --lane <l> --intent <why> [ops] [--dry-run] [--expected-revision n]` | `trees.apply_patch` | change a tree on a lane |
| `carbon lane list [--status open\|landed\|merged\|abandoned\|all]` | `lanes.list` | the workspace's lanes, newest first |
| `carbon lane create\|get\|diff\|conflicts\|review\|resolve\|approve\|land\|abandon` | `lanes.*` | lanes |
| `carbon clearance request <lane> --title <t> [--description <d>] [--reviewer <id>]...` | `clearances.request` | ask for clearance to land a lane |
| `carbon clearance request <lane> --upstream [--title <t>]` | `clearances.request` | from a lane on a fork, ask on its upstream; again, push the lane's change since |
| `carbon cut <name>` | `snapshots.cut` | a sealed snapshot of the whole workspace, named; a cut never moves, and the same name over the same state answers it (`replayed`) |
| `carbon cut prepare <name>` | `snapshots.prepare` | a candidate for a cut that `.cut-rules` gates: sealed, named by nothing yet |
| `carbon cut prepare <name> --from <candidate> --to <changeset> [--reason <why>] [--dry-run]` | `snapshots.prepare` | move an open candidate to another point of the trunk: a new candidate, approved again |
| `carbon cut approve <candidate> [--failure] [--note <why>]` | `snapshots.approve` | approve a candidate, or report a failure, bound to its manifest hash |
| `carbon cut <name> --candidate <id>` | `snapshots.cut` | name an approved candidate; refused until every matching rule is satisfied |
| `carbon cut notes --to <cut> [--from <cut>]` / `carbon cut list` | `cuts.notes` / `cuts.list` | notes from changeset intents; the cuts |
| `carbon release prepare -t <tree>` | `releases.prepare` | a candidate of one code tree, with a lane of its own that later landings do not reach |
| `carbon release show [n] [--notes]` / `carbon release list [--cuts]` | `releases.get` / `releases.list` | how a candidate or a release stands and what it waits for; a tree's releases and its cuts in one list |
| `carbon release fix --intent <why> [ops]` | `trees.apply_patch` | change the open candidate on its lane; its CI runs again |
| `carbon release make [--expect <hash>]` / `carbon release abandon <n> --reason <why>` | `releases.make` / `releases.abandon` | release the open candidate once its CI passed, or give it up |
| `carbon archive render\|push\|verify\|deploy-status` | `archives.*` | the git phenotype |
| `carbon archive publish --cut <cut> [TREE...] [--wait]` | `archives.render` + `archives.push` | render a cut and push it: the trees named and each tree they pin, those first, or with no tree every tree whose remote lacks it |
| `carbon archive push --wait` / `deploy-status --wait` | `archives.deploy_status` | follow the cut's Actions runs until they finish |
| `carbon seal verify ...` | (offline) | digests, trailers, seals and signatures, no network |
| `carbon call <tool> '<json>'` | any | any tool the server offers |
| `carbon exec -- <command> [args...]` | | run a command with the token, server and workspace in its environment; its exit code passes through |
| `carbon <name> [args...]` | | run the [extension](extensions.md) `carbon-<name>` found on `PATH`, with the environment of `carbon exec` |


Typed commands check the server's `tools/list` before calling: the server's
schema, not this binary, is authoritative, and a tool the server does not offer
is a clear error. The list is [kept between runs](authentication.md#kept-sessions)
for a short while, and never refuses anything by itself. `carbon call` reaches every tool, so the CLI never lags the
protocol; the ADR's form `carbon call trees.get --json '{"path_or_id":"repos/x"}'`
works as written. `workspace` is added when absent; a workspace the arguments
name is where the call acts, and only a `--workspace` or `CARBON_WORKSPACE`
naming another is refused.


Every command, argument and option is in the [command reference](reference.md),
generated from the CLI's own parser.

## In this guide

- [Install](install.md): binaries, checksums, building from source, and how
  versions track the Carbon MCP API.
- [Authentication and configuration](authentication.md): tokens, the keychain,
  servers and workspaces.
- [Working with the record](working-with-the-record.md): reading trees,
  patching on lanes, landing, and materializing build inputs.
- [Shipping](shipping.md): cuts, rendering the git phenotype, pushing, and
  following the deploys.
- [Offline verification](verification.md): checking digests, commit trailers
  and seals with no network.
- [CI and automation](ci.md): narrow tokens, lane checks, `carbon exec`.
- [The API catalog](api-catalog.md): the Carbon MCP API as canonical JSON.
- [Extensions](extensions.md): `carbon <name>` runs `carbon-<name>` from `PATH`.
- [Command reference](reference.md).

## Decisions behind it

ADR-0002 (*The Open-Source Carbon SCM CLI*), ADR-0003 (*The CLI's Code Tree,
GitHub Archive and Releases*), ADR-0004 (*Carbon MCP API Semantic
Versioning*) and ADR-0009 (*The Carbon MCP API Is the SCM Tools; Vendor Tools
Are Extensions*) in the `carbon-scm` workspace.
