---
title: The API catalog
description: The Carbon MCP API as one canonical JSON document: what it holds, how it is hashed, and how carbon captures, checks and compares it.
---

The Carbon MCP API is the SCM tools: the 74 tools the role table of
[specification chapter 8.2](https://carbon-scm.com/spec/identity-tokens-and-reach)
names, with their input schemas and descriptions (R8.3a). It holds no resource
and no prompt (ADR-0009 D1). A conforming server marks each of them in
`tools/list` with `_meta["carbon-scm.com/api"]` set to the API version it
serves, and marks no other tool so (D2). Anything else a server offers is that
server's own, documented and versioned by it; `carbon call` reaches it, and an
[extension](extensions.md) may wrap it. `carbon` keeps the API as one
canonical JSON document, [`api/catalog.json`](https://github.com/100monkeys-ai/carbon-cli/blob/main/api/catalog.json),
and carbon-scm.com publishes it at
[`/api/carbon-mcp-api.json`](https://carbon-scm.com/api/carbon-mcp-api.json)
with a [browsable reference](https://carbon-scm.com/docs/api).

## Capture, check, compare

```sh
carbon api catalog -o api/catalog.json   # capture the tools the server marks as the API
carbon api verify api/catalog.json       # offline: format, canonical form, hash, the 74 tools, version
carbon api diff api/catalog.json         # against the server now: + added, - removed, ~ changed
```

`api verify` and `api diff` exit `3` when the file fails a check or differs
from the server. `tools/list` answers what the calling token may see, so
capture with a token that holds every SCM tool (the full preset). `api catalog`
refuses a server that marks no tool as the API. Within one major version the
API only adds tools, so when the server speaks this carbon's major version and
the capture lacks any of the 74 SCM tools, `api catalog` and `api diff` refuse,
naming how many the token sees and which it is not offered, rather than write
or compare a partial catalog:

```text
error: this token sees 59 of the 74 SCM tools, so the capture would not be the
Carbon MCP API (tools/list answers what the token may see). Capture with a
token that holds every SCM tool (the full preset). Not offered to this token:
archives.push, archives.set_remote, …
```

A server of another major version (reached with `--ignore-version`) may define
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

- `api_version` is the server's `serverInfo.version` when that is a semantic
  version, and `null` when it is not. A server from before ADR-0004 D3
  advertises its build (a git SHA) instead; that value stays in
  `server.version`.
- `protocol_version` is the MCP protocol version `initialize` answered.
- `tools` are exactly the tools the server marked, each as it was listed
  without the marker. `resources` and `prompts` are always empty: the API
  defines none.
- `api verify` and the CLI's tests fail unless `tools` names exactly the 74 SCM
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
