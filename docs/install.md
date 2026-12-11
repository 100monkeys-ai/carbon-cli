---
title: Install
description: Binaries from GitHub Releases with SHA-256 checksums, building from source, and version lockstep with the Carbon MCP API.
---

> **No release is published yet.** The first, `1.0.0`, is cut when Carbon Forge
> advertises Carbon MCP API 1.0.0 (ADR-0004). Until then, build from source as
> below.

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

## Build from source

With Rust 1.85 or later, from the GitHub mirror:

```sh
cargo install --locked --git https://github.com/100monkeys-ai/carbon-cli
```

Or, once you have a `carbon` and a token, from the record itself:

```sh
carbon materialize -t repos/carbon-cli -w carbon-scm ./carbon-cli
cargo install --locked --path ./carbon-cli
```

## Versioning

`carbon`'s version is a semantic version **in lockstep with the Carbon MCP
API**: carbon `X.Y.Z` is the client for Carbon MCP API `X.Y.Z`.
`carbon --version` prints both:

```text
carbon 1.0.0 (Carbon MCP API 1.0.0)
```

After `initialize`, `carbon` reads the server's `serverInfo.version` and
compares it with its own:

| Server advertises | What carbon does |
| --- | --- |
| the same version | proceeds |
| same MAJOR, newer MINOR/PATCH | warns once on stderr (*upgrade from GitHub Releases*) and proceeds |
| same MAJOR, older | warns once and proceeds; typed commands still check the server's `tools/list` |
| another MAJOR | refuses, unless `--ignore-version` |
| no semantic version (e.g. a git SHA) | warns once that the server does not advertise a Carbon MCP API version, and proceeds |

"Once" means once per server and advertised version, not once per command:
carbon remembers the notices it has shown in `<user cache dir>/carbon/version-notices`
(or `$CARBON_CACHE_DIR`), and `--debug` always shows them.

`carbon version --server` (with no value, the configured server; or
`--server <url>`) and `carbon auth status --check` show both versions.

Binaries come only from GitHub Releases. A release is a Carbon cut named
`vX.Y.Z`: the cut pushes the tag `nn/vX.Y.Z` to the mirror, and the mirror's
release workflow builds the binaries, attaches them with SHA-256 checksums,
and fails if the tag's version is not the version in `Cargo.toml`.
