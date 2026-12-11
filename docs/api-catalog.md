---
title: The API catalog
description: The Carbon MCP API as one canonical JSON document: what it holds, how it is hashed, and how carbon captures, checks and compares it.
---

The Carbon MCP API is the tool catalog a Carbon SCM server serves at its MCP
endpoint: every tool with its input schema and description, the resource
templates and the prompts (ADR-0004 D1). `carbon` keeps that catalog as one
canonical JSON document, [`api/catalog.json`](https://github.com/100monkeys-ai/carbon-cli/blob/main/api/catalog.json),
and carbon-scm.com publishes it at
[`/api/carbon-mcp-api.json`](https://carbon-scm.com/api/carbon-mcp-api.json)
with a [browsable reference](https://carbon-scm.com/docs/api).

## Capture, check, compare

```sh
carbon api catalog -o api/catalog.json   # capture the server's catalog
carbon api verify api/catalog.json       # offline: format, canonical form, hash, version
carbon api diff api/catalog.json         # against the server now: + added, - removed, ~ changed
```

`api verify` and `api diff` exit `3` when the file fails a check or differs
from the server. `tools/list` answers what the calling token may see, so
capture with a token that holds every tool.

## What the document holds

```json
{
  "api_version": "1.0.0",
  "catalog_sha256": "…",
  "format": "carbon-mcp-catalog/1",
  "prompts": [ … ],
  "protocol_version": "2025-11-25",
  "resources": { "resources": [ … ], "templates": [ … ] },
  "server": { "name": "…", "version": "…" },
  "tools": [ { "name": "trees.get", "description": "…", "inputSchema": { … } }, … ]
}
```

- `api_version` is the server's `serverInfo.version` when that is a semantic
  version, and `null` when it is not. A server from before ADR-0004 D3
  advertises its build (a git SHA) instead; that value stays in
  `server.version`.
- `protocol_version` is the MCP protocol version `initialize` answered.
- `tools`, `resources` and `prompts` are exactly what the server listed.

## Canonical form

Two captures of the same surface are the same bytes:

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
cut that carries it, beside the latest at `/api/carbon-mcp-api.json`.

## Two versions

The CLI's version and the Carbon MCP API version are separate (ADR-0004 D4, as
revised): a CLI release does not version the API, and an API version is not
bumped for a CLI change. The API version `carbon` speaks is one constant in its
source, `mcp_api_version!`. The CLI's tests fail when `api/catalog.json` is not
canonical, when its hash does not match, or when its `api_version` is not that
constant (D6). A catalog whose server advertised no version passes with a
note.
