---
title: CI and automation
description: Narrow tokens in CI, building and approving a lane, handing the token to a build with carbon exec, and machine-readable output.
---

## Tokens in CI

Give CI the narrowest token that does the job, in `CARBON_TOKEN`: a read-only
token for `materialize` and `deploy-status`, a lane-scoped token for writes. A
token is never a command-line argument and `carbon` never prints it.
`CARBON_TOKEN` comes before any profile's sign-in, so CI needs no profile.

## Building on a lane

ADR-0003 D4's lane check, with a read-only, lane-scoped token:

```sh
carbon materialize --lane cli/initial ./src-tree
cd src-tree && cargo fmt --check && cargo clippy --all-targets -- -D warnings && cargo test
carbon lane approve cli/initial --note "ci: fmt, clippy, test on <manifest_sha256>"
```

## Handing the token to another program

`carbon exec` runs a command with `CARBON_TOKEN`, `CARBON_SERVER`,
`CARBON_PROFILE`, and `CARBON_WORKSPACE`, `CARBON_INSTANCE` and `CARBON_TREE`
when set, in its
environment, from the same
sources `carbon` itself uses (the keychain locally, `CARBON_TOKEN` in CI). The
child's exit code passes through.

```sh
carbon exec -- npm run sync
```

carbon-scm.com builds this way: its build reads the specification pages and
this CLI's documentation from the record over MCP.

## Machine-readable output

Every command takes `--json`. Errors print `{"error": "..."}` on stdout as
well as a message on stderr. Exit status: `0` success, `1` error, `2` usage,
`3` a verification failed, `4` a write was refused because what it replaces
changed since it was read (`stale_base`: read it again and redo the change),
`5` a write was refused because it names no version it read (`base_required`),
`75` the server answered a notice in place of the
result and carried nothing out: read the notice on stdout, close it with the
call it gives, and send the same call again. `carbon` does neither by itself.

```sh
carbon materialize -t repos/app --cut release-42 ./build --json > build.receipt.json
carbon archive publish --cut release-42 --wait repos/app --json | jq '.success'
```
