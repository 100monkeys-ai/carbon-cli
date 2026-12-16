---
title: The API catalog
description: The Carbon MCP API as one canonical JSON document: what it holds, how it is hashed, and how carbon captures, checks and compares it.
---

The Carbon MCP API is the SCM tools: the 70 tools the role table of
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
carbon api verify api/catalog.json       # offline: format, canonical form, hash, the 70 tools, version
carbon api diff api/catalog.json         # against the server now: + added, - removed, ~ changed
```

`api verify` and `api diff` exit `3` when the file fails a check or differs
from the server. `tools/list` answers what the calling token may see, so
capture with a token that holds every SCM tool (the full preset). `api catalog`
refuses a server that marks no tool as the API. Within one major version the
API only adds tools, so when the server speaks this carbon's major version and
the capture lacks any of the 70 SCM tools, `api catalog` and `api diff` refuse,
naming how many the token sees and which it is not offered, rather than write
or compare a partial catalog:

```text
error: this token sees 56 of the 70 SCM tools, so the capture would not be the
Carbon MCP API (tools/list answers what the token may see). Capture with a
token that holds every SCM tool (the full preset). Not offered to this token:
archives.push, archives.set_remote, …
```

A server of another major version (reached with `--ignore-version`) may define
another set of tools, and is captured as it marks them.

## What the document holds

```json
{
  "api_version": "1.14.1",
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
- `api verify` and the CLI's tests fail unless `tools` names exactly the 70 SCM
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
