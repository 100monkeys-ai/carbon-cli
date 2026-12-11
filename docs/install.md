---
title: Install
description: Install carbon from crates.io with cargo, or download a binary from GitHub Releases with SHA-256 checksums; carbon's own version is separate from the Carbon MCP API version it speaks.
---

> **No release is published yet.** The first, `1.0.0`, is cut when Carbon Forge
> advertises Carbon MCP API 1.0.0 (ADR-0004), and it publishes the crate and the
> binaries below. Until then, build from the mirror:
> `cargo install --locked --git https://github.com/100monkeys-ai/carbon-cli`.

## From crates.io

With Rust 1.85 or later:

```sh
cargo install --locked carbon-scm-cli
```

The crate is `carbon-scm-cli`; the command it installs is `carbon`. Run the
same command again to upgrade, or pin a version with `--version X.Y.Z`.

## A binary from GitHub Releases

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

## From the record

Once you have a `carbon` and a token, you can build any revision from the
record itself, a lane or a cut included:

```sh
carbon materialize -t repos/carbon-cli -w carbon-scm ./carbon-cli
cargo install --locked --path ./carbon-cli
```

## Versioning

There are two versions, kept apart. `carbon`'s own version is a semantic
version of the CLI: a fix or a new command moves it, and the API does not
move. The **Carbon MCP API** version is the server's surface, and moves only
when that surface changes. Each `carbon` speaks one Carbon MCP API version,
the `api_version` of its `api/catalog.json`. `carbon --version` prints both:

```text
carbon 1.0.0 (Carbon MCP API 1.0.0)
```

After `initialize`, `carbon` reads the server's `serverInfo.version` and
compares it with the Carbon MCP API version it speaks:

| Server advertises | What carbon does |
| --- | --- |
| the same version | proceeds |
| same MAJOR, newer MINOR/PATCH | warns once on stderr (*upgrade with `cargo install --locked carbon-scm-cli` or from GitHub Releases*) and proceeds |
| same MAJOR, older | warns once and proceeds; typed commands still check the server's `tools/list` |
| another MAJOR | refuses, unless `--ignore-version` |
| no semantic version (e.g. a git SHA) | warns once that the server does not advertise a Carbon MCP API version, and proceeds |

"Once" means once per server and advertised version, not once per command:
carbon remembers the notices it has shown in `<user cache dir>/carbon/version-notices`
(or `$CARBON_CACHE_DIR`), and `--debug` always shows them.

`carbon version --server` (with no value, the configured server; or
`--server <url>`) and `carbon auth status --check` show both versions.

Releases come only from release cuts. A release is a Carbon cut named
`vX.Y.Z`: the cut pushes the tag `nn/vX.Y.Z` to the mirror, and the mirror's
release workflow fails unless the tag's version is the version in
`Cargo.toml`. It then publishes `carbon-scm-cli` `X.Y.Z` to crates.io, unless
that version is already there, builds the binaries, and attaches them with
SHA-256 checksums to a GitHub Release.
