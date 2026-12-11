---
title: Authentication and configuration
description: Where carbon finds its token, how it stores it, and the server, workspace and instance defaults.
---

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
carbon config set server https://carbon.example.com/api/mcp   # any other conforming server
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
