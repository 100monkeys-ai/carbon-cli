---
title: Authentication and configuration
description: Sign in through the browser with OAuth, or use a token; where carbon keeps either; and the server, workspace and instance defaults.
---

## Sign in

```sh
carbon auth login                                     # opens your browser; approve, and you are signed in
carbon auth status --check                            # how you are signed in (never a token), and both versions
carbon auth logout                                    # revokes the sign-in and forgets it
```

`carbon auth login` signs in through your browser with OAuth (carbon-scm
ADR-0008): no token to create or copy. It finds the server's authorization
server from its OAuth metadata, registers itself, opens the consent page, and
takes the answer on a one-time `http://127.0.0.1:<port>/callback` listener,
with PKCE. The sign-in is kept in the OS keychain (Secret Service on Linux,
Keychain on macOS, Credential Manager on Windows), one entry per server URL,
and renews itself: an access token lasts an hour and is refreshed before it
runs out; the refresh lasts 30 days. `--no-browser` prints the URL instead of
opening it. The browser must run on the same machine, because the redirect
comes back to `127.0.0.1`; over SSH, use a token.

### Tokens

Tokens still work, and CI should use them: a browser sign-in is for people.

```sh
carbon auth login --with-token   # paste an API token; input is hidden; checked against the server
```

With stdin not a terminal, `carbon auth login` reads a token from stdin, so
scripts keep working. A token is never accepted as a command-line argument,
never printed, and never written to a plain file by `carbon` (ADR-0002 D4).
`carbon` uses, in order:

1. `--token-stdin`: the first line of stdin (`printf '%s\n' "$TOKEN" | carbon --token-stdin ...`);
2. `CARBON_TOKEN`;
3. the OS keychain: the sign-in, or a token stored by `auth login --with-token`.

In CI use `CARBON_TOKEN` with narrowly scoped tokens: a read-only token for
`materialize`, a lane-scoped token for writes.

On Carbon Forge every instance's host serves the same MCP server, so any
token works at the default `https://carbonforge.dev/api/mcp` as well as at
`<instance>.carbonforge.dev`. What a credential reaches is its own scope, not
the host you call: an instance-scoped token reaches its instance, an apex
token every instance you belong to. On the consent page of a browser sign-in,
choose the reach the same way: tick **Apex** to reach every instance you
belong to, or leave it off to bind the sign-in to the instance whose host you
signed in at. Pass `--instance` (or `CARBON_INSTANCE`) to resolve a workspace
slug within an instance.

To give the credential to another program, for example a build script that reads
the record, run it under `carbon exec`. The child gets `CARBON_TOKEN` (with a
sign-in, a fresh access token, good for an hour),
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
