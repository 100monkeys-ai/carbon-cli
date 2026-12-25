---
title: Extensions
description: carbon <name> runs the program carbon-<name> found on PATH, with the environment of carbon exec, as git and cargo do.
---

`carbon <name> [args...]`, where `<name>` is not a built-in command, runs the
program `carbon-<name>` found on `PATH` (ADR-0009 D6). This is how a vendor, or
anyone, adds commands to `carbon` without a change to it: a server's own tools,
beside the Carbon MCP API, can have their own `carbon-<vendor>` program.

```sh
carbon acme report --since 1.2.0      # runs: carbon-acme report --since 1.2.0
```

## What an extension gets

- **Its arguments, unchanged**: everything after `<name>`, as typed. Options
  written before `<name>` are carbon's own (`carbon -w <workspace> acme ...`).
- **stdin, stdout and stderr**, inherited.
- **The environment of `carbon exec`**: `CARBON_SERVER`, `CARBON_PROFILE` (the
  profile carbon chose, so a `carbon` inside the extension acts as the same one),
  `CARBON_WORKSPACE`, `CARBON_INSTANCE` and `CARBON_TREE` when set, and
  `CARBON_TOKEN`: the token,
  or a fresh OAuth access token, from the same sources `carbon` uses (the
  keychain locally, `CARBON_TOKEN` in CI). The token reaches only the child;
  carbon never prints it. As with `carbon exec`, a sign-in is needed: with no
  token, carbon refuses before running anything.
- **Its exit code** becomes carbon's.

## Rules

- **A built-in command always wins.** No extension can shadow one:
  `carbon-version` on `PATH` is never run by `carbon version`.
- **The first on `PATH` wins** when several directories hold `carbon-<name>`.
  It must be an executable file (on Windows, any extension in `PATHEXT`).
- **With no such program**, `carbon <name>` fails as an unknown command does:
  `unrecognized subcommand`, exit `2`.
- **`carbon help`** lists the extensions it finds, after the commands.

## No plugin interface

An extension is any program, in any language. carbon defines nothing beyond
the above and promises nothing about what an extension does. Running one is
your choice, as running a program under `carbon exec` is: it receives your
token.

A vendor's tools need no extension to be reached: `carbon call <tool> '<json>'`
calls any tool a server offers. They are not part of the Carbon MCP API, which
is the SCM tools of the specification ([The API catalog](api-catalog.md)).

## Carbon Forge's extension

`carbon` holds only commands over the specification's SCM tools (ADR-0009,
Update of 2026-12-21). Carbon Forge's own commands are in its extension,
`carbon-forge`, whose code and version are Carbon Forge's, not `carbon`'s:
`carbon forge ground`, `carbon forge grounding patch`, `carbon forge ledger
import|archive|unarchive|delete|restore`, `carbon forge import git`, `carbon
forge grant request`, `carbon forge decision link|unlink` and `carbon forge
tree archive|unarchive|delete|restore`. Those are the commands that moved out of
`carbon`; `carbon-forge` 1.0.0 has more (`item`, `question`, `notice`, `seat`,
`propose`, `pipeline`, `migrate`, `workspace`), and `carbon forge --help` lists
them all. It makes each of its calls with
`carbon call`, under the profile `carbon` chose.

## Extensions in a release

A release of `carbon` may carry extensions, packaged beside `carbon` in every
archive so that `carbon <name>` works on install (ADR-0009, Update of
2026-12-22). `release/extensions.json` names them at the release's cut, each
by `name` (the program is `carbon-<name>`), `repository` (its open code),
`tag` and `version`:

```json
{
  "format": "carbon-release-extensions/1",
  "extensions": [
    { "name": "forge", "repository": "https://github.com/100monkeys-ai/carbon-forge-cli", "tag": "nn/X.Y.Z", "version": "X.Y.Z" }
  ]
}
```

The release workflow builds each one from its repository at that tag for
every target, refuses one whose `Cargo.toml` says another version, and builds
it with `CARBON_MCP_API_VERSION` set to the Carbon MCP API version this
`carbon` speaks, so the extension can refuse a `carbon` that speaks another.
The release's notes name each extension and its version. A release that names
none ships `carbon` alone. An extension keeps its own version: carrying it
moves neither `carbon`'s nor the API's.

`carbon upgrade` installs them with `carbon`, in the same folder, and adds the
ones a `carbon` of the same release lacks. When `carbon <name>` finds no
program and this release carries `carbon-<name>`, the error says how to
install it.
