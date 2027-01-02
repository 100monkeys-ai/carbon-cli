---
title: The API catalog
description: The Carbon MCP API as one canonical JSON document: what it holds, how it is hashed, and how carbon captures, checks and compares it.
---

The Carbon MCP API is the SCM tools: the tools the role table of
[specification chapter 8.2](https://carbon-scm.com/spec/identity-tokens-and-reach)
names, with their input schemas and descriptions (R8.3a). It holds no resource
and no prompt (ADR-0009 D1). A conforming server marks each of them in
`tools/list` with `_meta["carbon-scm.com/api"]` set to the API version it
serves, and marks no other tool so (D2). Anything else a server offers is that
server's own, documented and versioned by it; `carbon call` reaches it, and an
[extension](extensions.md) may wrap it. `carbon` keeps the API as one
canonical JSON document, [`api/catalog.json`](https://github.com/100monkeys-ai/carbon-cli/blob/main/api/catalog.json),
which is not captured from any server: it states the specification, where each
SCM tool is stated in a `carbon-tool` block and the API version in a
`carbon-api` block (carbon-scm ADR-0004 D6 and ADR-0009, Updates of
2026-12-20). carbon-scm.com's `scripts/spec-catalog.mjs` generates such a file,
or it is written from the specification and compared with it, as 5.1.0's was.
carbon-scm.com publishes the same catalog at
[`/api/carbon-mcp-api.json`](https://carbon-scm.com/api/carbon-mcp-api.json)
with a [browsable reference](https://carbon-scm.com/docs/api).

## Capture, check, compare

```sh
carbon api catalog -o served.json       # capture the tools the server marks as the API
carbon api verify api/catalog.json       # offline: format, canonical form, hash, the SCM tools, version
carbon api diff api/catalog.json         # against the server now: + added, - removed, ~ changed
```

`api verify` and `api diff` exit `3` when the file fails a check or differs
from the server. `tools/list` answers what the calling token may see, so
capture with a token that holds every SCM tool (the full preset). `api catalog`
refuses a server that marks no tool as the API. Within one major version the
API only adds tools, so when the server speaks this carbon's major version and
the capture lacks any of the SCM tools, `api catalog` and `api diff` refuse,
naming how many the token sees and which it is not offered, rather than write
or compare a partial catalog:

```text
error: this token sees <seen> of the <all> SCM tools, so the capture would not be the
Carbon MCP API (tools/list answers what the token may see). Capture with a
token that holds every SCM tool (the full preset). Not offered to this token:
archives.push, archives.set_remote, …
```

A server of another major version than the catalog's may define
another set of tools, and is captured as it marks them.

## Compare two API versions

carbon-scm.com serves every released Carbon MCP API version at
`/api/carbon-mcp-api-X.Y.Z.json`. `carbon api diff --from` compares two of
them, or one with the server, before you move to it:

```sh
carbon api diff --from 2.0.0 --to 2.1.0   # two released versions
carbon api diff --from 2.1.0              # 2.1.0 against the server's API now (--to server)
```

```text
Carbon MCP API 2.0.0 -> 2.1.0: compatible
+ compatible tokens.end_spawn: tool added
+ compatible tokens.spawn: tool added
```

Each change to a tool or an argument is marked `+` added, `-` removed or `~`
changed, and **breaking** or **compatible** by the rules that move the API's
own version (ADR-0004 D2): a removed tool or argument, a newly required
argument and a narrowed schema are breaking; an added tool, an optional
argument, a widened schema (an `enum` value or a type added, a bound relaxed)
and a description are compatible. A schema change that is not plainly a
widening is reported as breaking. The command exits `3` on any breaking change,
so CI can gate on it. `--json` prints `{from, to, breaking, changes: [{mark,
subject, breaking, detail}]}`. `CARBON_SITE_URL` names another site.

## What the document holds

```json
{
  "api_version": "3.0.0",
  "catalog_sha256": "…",
  "format": "carbon-mcp-catalog/1",
  "prompts": [],
  "protocol_version": "2025-11-25",
  "resources": { "resources": [], "templates": [] },
  "server": { "name": "…", "version": "…" },
  "tools": [ { "name": "trees.get", "description": "…", "inputSchema": { … } }, … ]
}
```

- `api_version` is the Carbon MCP API version the server implements, its
  `initialize` answer's `_meta["carbon-scm.com/api"]`, when that is a
  semantic version, and `null` when it is not or is absent (carbon-scm
  ADR-0009, Update of 2026-12-20). `server` is the server's own
  `serverInfo`: its name and its own version, not the API's.
- `protocol_version` is the MCP protocol version `initialize` answered.
- `tools` are exactly the tools the server marked, each as it was listed
  without the marker. `resources` and `prompts` are always empty: the API
  defines none.
- `api verify` and the CLI's tests fail unless `tools` names exactly the SCM
  tools.

## Canonical form

Two captures of the same surface are the same bytes:

- each tool is kept without `_meta["carbon-scm.com/api"]`, which names the
  version and so is not in the hash, and without `_meta` when nothing else is
  left in it;
- every object's keys are sorted, at every depth;
- `tools` and `prompts` are sorted by `name`, resources by `uri`, resource
  templates by `uriTemplate`;
- the file is that value pretty-printed with two-space indents and one final
  newline;
- it records nothing about time or about who captured it.

`catalog_sha256` is the SHA-256 of the compact canonical JSON (sorted keys,
no whitespace) of the object holding only `prompts`, `resources` and `tools`.
It names the surface, not its version: a PATCH release that changes no schema
or description keeps the hash.

## One file, every version

The tree holds one catalog, `api/catalog.json`, and its `api_version` says
which Carbon MCP API version it is. Earlier versions are not kept beside it:
each release cut seals the catalog it carries, and carbon-scm.com serves every
API version at `/api/carbon-mcp-api-X.Y.Z.json`, read at the latest release
cut that carries it, beside the latest at `/api/carbon-mcp-api.json`. The site
publishes and compares only the SCM tools of each cut's catalog, re-hashed, so
release cut `v1.0.0`, which still carries every tool Carbon Forge served, reads
as the API alone (ADR-0009 D4).

## Two versions

The CLI's version and the Carbon MCP API version are separate (ADR-0004 D4, as
revised): a CLI release does not version the API, and an API version is not
bumped for a CLI change. The API version `carbon` speaks is one constant in its
source, `mcp_api_version!`. The CLI's tests fail when `api/catalog.json` is not
canonical, when its hash does not match, or when its `api_version` is not that
constant (D6). A catalog whose server advertised no version passes with a
note.

## Changes by API version

What each Carbon MCP API version changed from the one before it, since 1.17.0,
the version `carbon` 1.11.0 spoke. Each server's own catalog page keeps the
whole history.

- **5.1.0** (MINOR, eight tools and optional arguments added). A code tree has
  releases (carbon-scm ADR-0025): `releases.prepare`, `releases.make`,
  `releases.abandon`, `releases.get` and `releases.list`, and
  `releases.withdraw`, `releases.pause` and `releases.resume`, which only a
  person signed in on the web may call. `trees.get`, `trees.materialize`,
  `archives.render`, `archives.prepare`, `archives.verify` and
  `archives.deploy_status` take `release`, a release's number, and the last one
  takes it in place of `cut`, which its schema no longer requires.
  `lanes.drop_patch` takes a `reason`, required only on the lane of a released
  candidate. `hooks.create` takes four `release.*` events, and a lane answers
  `release`. `carbon release` and `--release` use them; see
  [A release of one code tree](shipping.md#a-release-of-one-code-tree).
- **5.0.0** (MAJOR, calls 4.x took are refused). A `patch` that names every
  line of a file, and a tree resolution that writes a file whole, need
  `replaces`. `library.put_at_path` that replaces an entry names the revision
  it read where the workspace requires a seen base. An `override` of
  `lanes.land` or `snapshots.cut`, and an approval that counts as a person's,
  are taken only from a person signed in on the web. Added:
  `lanes.link_item` and `lanes.unlink_item` name the items a lane serves
  (carbon-scm ADR-0019), with `items` and `owner_seat` on `lanes.create`;
  `snapshots.prepare` moves an open candidate with `from` and `to`, and
  `archives.render` takes `candidate` and `queue`; every write takes `dry_run`;
  `trees.get` and `trees.materialize` take `trunk_revision_id` with `lane`; and
  a write that changes nothing answers `unchanged` instead of a refusal. No
  `carbon` carried its catalog; `carbon` 5.8.0 accepts a 5.x server.
- **4.4.0** (MINOR, an optional argument and two codes added).
  `archives.deploy_status` names the failed jobs of a failed GitHub run and
  takes an optional `log_job`, one such job's id, to answer the end of its
  log. A write refused for its base says so in the error's `data.code`:
  `stale_base` where what it replaces changed since it was read,
  `base_required` where it names no version it read. No `carbon` carried it.
- **4.3.0** (MINOR, optional arguments added and two arguments widened).
  `seats.get`'s `seat` and `seats.list`'s `parent` also take a seat's
  reference, `<workspace>/<key>`, in up to 128 characters. `lanes.get`,
  `lanes.list` and `lanes.conflicts` take an optional `fields`, the names of
  the fields to answer. Answers that name who made a write may carry
  `acted_as`, the seat and the session. No `carbon` carried it.
- **4.2.0** (MINOR, optional arguments added). `clearances.request`,
  `lanes.land` and `trees.set_visibility` take an optional `explanation`
  (`what`, `if_yes`, `if_no`) and `advice` (`answer`, `why`): the plain words a
  person reads first when the call waits for their answer. A call that waits
  for nobody needs neither. The descriptions of the `regex` arguments of
  `trees.apply_patch` and `trees.grep` name RE2, which has no lookaround and no
  backreferences; that is 4.1.1, a PATCH that no `carbon` carried. The tools
  are those of 4.1.0.
- **4.1.0** (MINOR, Jeshua's word, ADR-0004 D7; carbon-scm ITEM-49). The tools
  of 4.0.0 as `carbon` 5.0.0 carries them and Carbon Forge serves them
  (`catalog_sha256` `38a68b75…`), under a new version. Release cut 4.0.0
  carried an earlier 4.0.0 catalog (`2b13decd…`), in which
  `trees.apply_patch`'s upsert took no `replaces`; that argument, and the
  description that names it, are what moved since. Two release cuts carrying
  one version with different catalogs stop carbon-scm.com's build (ADR-0004
  D6), so the catalog takes a version of its own. `carbon` 5.5.0 speaks 4.1.0.
- **4.0.0** (MAJOR). A person accepts every seat an agent makes or retires
  (carbon-scm ADR-0016, Carbon SCM R8.15b, R8.17a, R8.3b to R8.3d).
  `tokens.spawn` naming a new label proposes the child seat to a person and
  mints nothing; once it is accepted, `tokens.spawn` with `proposal` starts
  it. `tokens.end_spawn` suspends the child at once and proposes its
  retirement. A 3.x client reads neither answer, so the version is a MAJOR.
  `seats.list` (live seats unless `include_retired`, `parent`, `children`,
  `caps`) and `seats.get` join the API. `carbon spawn` waits on the proposal
  as `carbon grant request` does, and `carbon seats list` and `carbon seats
  get` read seats. A render or push an `.archive-rules` row gates is
  prepared, approved and run once (carbon-scm ADR-0010 D8, Carbon SCM R7.25 to
  R7.32): `archives.prepare`, `archives.approve` and `archives.pending` join
  the API, `archives.render` and `archives.push` take `pending`,
  `archives.set_remote` answers `push_held`, and `snapshots.list` takes
  `candidates_awaiting`. `carbon archive prepare`, `approve` and `pending`
  drive them, and `carbon archive render` and `push` take `--pending`.
  `trees.apply_patch`'s upsert takes `replaces` (`generated`, `vendored` or
  `rewrite`), required when it replaces an existing text file whole and
  admitted where the workspace's `.replace-rules` page says (carbon-scm
  ADR-0017). 4.0.0 is published at the cut of 2026-12-21 with this catalog,
  `carbon` 5.0.0's.
- **3.6.0** (MINOR). A tree resolution amends its row (Carbon Forge ADR-0204,
  Update of 2026-12-20, Carbon SCM R5.43a): `lanes.resolve` carries every entry
  of the patch it does not name, with its recorded base, takes `drop_entries`
  to take entries out (refused for a path the patch does not write), and
  answers `carried` and `dropped`. A tree row's conflicts name every failing
  sub-file substitution, not only the first. `carbon lane resolve <patch-id>
  --computed-against <revision|none>` resolves one conflicting tree patch with
  it: the entries it names are rewritten against the trunk, and every other
  entry of the patch is carried unchanged. 78 SCM tools. carbon 3.2.0, on
  the same API, adds `carbon spawn --brief-workspace <WORKSPACE>` for a brief
  in another workspace (see 3.2.0), and runs on a thread with an 8 MiB stack
  on every platform: a debug build's `carbon reference` overflowed Windows'
  1 MiB main stack.
- **3.5.0** (MINOR, a tool added). `sessions.report_usage` (Carbon Forge
  ADR-0234, Carbon SCM R8.19): a session's usage since its last report (input
  and output tokens, a cost with its currency, the harness's window figures
  and free fields), stored as reported and counted up the seat's chain, so the
  reference client reports for the children it spawns (R13.24). 78 SCM tools.
- **3.4.0** (MINOR). Land what you tested (carbon-scm ADR-0006, Update of
  2026-12-20, Carbon SCM R5.29a): `lanes.land` takes
  `expected_composition_hash` and refuses (code `conflict`), writing nothing, a
  lane whose composition hash (R5.35) has changed since, naming the current
  hash and the changesets that moved the trunk under the lane. `lanes.get` and
  the dry run answer `composition_hash`; a landing answers it and each tree's
  `manifest_sha256`. `carbon materialize --lane` records the hash in its
  marker, and `carbon lane land` sends it (`--expect`, `--no-expect`); see
  [Land what you tested](working-with-the-record.md#land-what-you-tested).
  77 SCM tools.
- **3.3.0** (MINOR, two tools added). Lane checkpoints (carbon-scm ADR-0014):
  `lanes.set_checkpoint` and `lanes.unset_checkpoint` name a live lane patch;
  `trees.put`, `trees.apply_patch`, `library.put_at_path` and
  `pages.apply_patch` with `lane` take `checkpoint`; `trees.get` and
  `trees.materialize` read a lane `through` a checkpoint and answer `through`
  and `composition_hash`; a perspective ref may be `lane:<label>@<checkpoint>`;
  `lanes.get` answers `checkpoints`. A checkpointed row is never folded, and
  leaves the lane only by its resolution. `carbon materialize --through`
  reads through one. 77 SCM tools.
- **3.2.0** (MINOR). `tokens.spawn` takes an optional `brief`, a page or record
  by reference, set on the child seat in the spawn's transaction (carbon-scm
  ADR-0015, Carbon SCM R8.15a); refused with `renew`, and a target it cannot
  resolve mints nothing. Its reply answers `brief`. `carbon spawn --brief
  <KEY|ID|PATH[#HEADING]>` sets it, naming a record or page in the child
  seat's own workspace, or with `--brief-workspace <WORKSPACE>` (slug or
  UUID) in another, as `brief.target_workspace`. From carbon 3.1.0 the harness command comes only
  after `--` (`carbon spawn [OPTIONS] --seat <LABEL> -- <COMMAND>...`): a
  flag before it is no longer taken as the command. 75 SCM tools.
- **3.1.0** (MINOR, a tool added). `tokens.renew` (Carbon Forge ADR-0234,
  Update of 2026-12-20): a spawned child renews its own token for the same
  child seat and session, with its reach, tools and role as its seat grant
  holds them now, for the grant's token life and never past the grant. It
  refuses naming the reason in `fields.renew` (`seat_ended`, `grant_revoked`,
  `grant_expired`, `spawn_off`, `seat_out_of_reach`, `parent_stopped`,
  `parent_silent`); the replaced token is revoked, and presented again it ends
  the child. A leaked child token lives while it is renewed, up to its grant's
  expiry; revoking the grant stops it. 75 SCM tools.
- **3.0.0** (MAJOR, a narrowing). A cut says what it is (carbon-scm ADR-0010
  D5 to D7): `snapshots.cut` requires `name` and `scope: "workspace"`, each
  refused with a sentence naming it, where an unnamed cut sealed a permanent
  snapshot of the whole workspace. The same name over the same state answers
  that cut with `replayed: true` and writes nothing; over a moved state it is
  refused. `snapshots.void` voids a snapshot no cut names, as a workspace
  admin's own act, so every token is refused; `snapshots.list` takes
  `include_void`, and `snapshots.get` and `snapshots.list` answer `voided`. The
  API has 74 SCM tools. `carbon cut` requires a name and sends both, and this
  carbon refuses every 2.x server.
- **2.2.0** (MINOR). No write without a seen base on code trees (Carbon
  Forge ADR-0235): every workspace has `require_seen_base` on unless a person
  turned it off, so a `trees.put` or `trees.apply_patch` that replaces, removes
  or moves a whole entry names the hash it read in `expected_entries` (or, on
  the trunk, the revision it read as `expected_revision_id`), or is refused; a
  stale hash is refused answering `current_entries.<path>`, what the view holds
  now. `workspaces.get_settings` answers `requireSeenBase`. `carbon patch` names
  every whole entry's base, from the materialize marker, `--base <revision>` or
  `--expect`, and refuses without one; `--overwrite` is gone. An archive push's job is
  visible (Carbon Forge ADR-0192, zaru ITEM-902): `archives.push` and a repeat
  of it answer `job`, the git.push job's state, and `archives.deploy_status`
  answers `push_job`, the tree's latest push job.
- **2.1.0** (MINOR, two tools added). Child seats: `tokens.spawn` starts a
  child of a session under a seat grant that allows spawning, a child seat
  under the session's seat counted against the grant's `max_children`, and a
  child token narrowed from the session's (workspaces, each optionally held to
  a tree path and lane; tools; role cap; life), whose secret is answered once;
  with `renew`, it mints a live child a fresh token for the same child seat.
  `tokens.end_spawn` ends a child. The API has 73 SCM tools. `carbon spawn`
  uses both.
- **2.0.0** (MAJOR, a narrowing). `lanes.resolve` requires
  `computed_against`: the trunk revision of the conflicting row's tree, library
  entry, page or atom that the resolution was computed from, or `null` when
  the trunk held none. A resolution that writes a file the trunk changed after
  that revision is refused, naming the files and the revisions that changed
  them, and the new row's base is that revision, never the trunk's at the call.
  `lanes.conflicts` answers each conflict's `trunk_revision_id`, the revision it
  was read at; `carbon lane review` prints it as the `computed_against` to send.
  Before 2.0.0, a whole-file resolution computed from an older trunk was stored
  against the trunk's current base, so its landing could silently revert what
  had landed in the meantime. `carbon` 2.0.0 speaks this version and refuses a
  1.x server unless `--ignore-version` is given.
- **1.18.1** (PATCH, a description). `lanes.diff`'s description names a tree's
  entries in conflict, which are answered apart from those that apply.
- **1.18.0** (MINOR, a tool added). `tokens.exchange` exchanges a person's own
  credential for a short-lived token under one of their seat grants, with no
  refresh token. The API has 71 SCM tools. `carbon` uses it for a profile
  bound to a seat grant.

`lanes.land`'s `override` (since 1.15.0), a workspace admin's waiver of
landing rule rows, is `carbon lane land --override <ROW> --override-reason
<REASON>` from `carbon` 2.0.0.
