---
title: Install
description: Install carbon from crates.io with cargo, or download a binary from GitHub Releases with SHA-256 checksums; upgrade it in place with carbon upgrade; carbon's own version is separate from the Carbon MCP API version it speaks.
---

## From crates.io

With Rust 1.89 or later:

```sh
cargo install --locked carbon-scm-cli
```

The crate is [`carbon-scm-cli`](https://crates.io/crates/carbon-scm-cli); the
command it installs is `carbon`. Every release is published there. Run the
same command again to upgrade, or pin a version with `--version X.Y.Z`.

cargo installs `carbon` alone. `carbon upgrade` then adds the extensions its
release carries, such as `carbon-forge`, beside it.

## A binary from GitHub Releases

Download a binary for your platform from
[GitHub Releases](https://github.com/100monkeys-ai/carbon-cli/releases):
Linux x86_64 and aarch64 (static, musl), macOS universal, Windows x86_64. Each
release lists SHA-256 checksums in `SHA256SUMS`:

```sh
curl -LO https://github.com/100monkeys-ai/carbon-cli/releases/download/nn/5.10.0/carbon-5.10.0-x86_64-unknown-linux-musl.tar.gz
curl -LO https://github.com/100monkeys-ai/carbon-cli/releases/download/nn/5.10.0/SHA256SUMS
sha256sum --ignore-missing -c SHA256SUMS
tar xzf carbon-5.10.0-x86_64-unknown-linux-musl.tar.gz
install carbon-5.10.0-x86_64-unknown-linux-musl/carbon* ~/.local/bin/
```

The archive holds `carbon` and, beside it, each extension the release carries,
such as `carbon-forge`, the program `carbon forge` runs. The last line installs
them all. The release's notes name each extension and its version
([Extensions](extensions.md)).

Releases are **checksummed, not signed**: `SHA256SUMS` proves a download is
the file the release published, not who published it.

## Upgrading

`carbon upgrade` replaces the running `carbon` with another release, for this
platform, from GitHub Releases:

```sh
carbon upgrade               # the newest release that speaks the server's Carbon MCP API MAJOR
carbon upgrade --to 5.10.0    # this release
carbon upgrade --to 5.10.0 --path ~/bin/carbon   # replace another file
```

It reads which release speaks which Carbon MCP API version from the release
index, `https://carbon-scm.com/cli/releases.json`, which carbon-scm.com
generates from the release cuts (`CARBON_SITE_URL` names another site). It
downloads the platform's asset and the release's `SHA256SUMS`, refuses an
asset that `SHA256SUMS` does not list or whose hash differs, and replaces the
binary atomically: the new file is written beside the old one, then renamed
over it. It says, every time, that releases are checksummed and not signed.

It installs the extensions the release carries beside `carbon` too, and says
when `PATH` would find another one or none. When `carbon` is already the
release chosen, it adds only the extensions that are missing. `carbon` 5.0.1
and older replaced `carbon` alone: after upgrading from one of them, run
`carbon upgrade` once more.

Without `--to` it never installs an older release in place of a `carbon` that
accepts the server's MAJOR. The index lists a release only once carbon-scm.com
has been deployed after its cut, so for a while its newest may be older than
the `carbon` you run.

### What changes before you upgrade

`carbon changes` compares two releases before you switch, so a script can be
checked against the new one first:

```sh
carbon changes --from 2.0.0 --to 2.1.0
carbon changes --from 2.0.0             # to the latest release
```

It reports three things, each change marked `+` added, `-` removed or `~`
changed, and **breaking** or **compatible**:

- **The CLI's surface**: commands, flags and arguments, the environment
  variables carbon reads, its exit codes, and each command's `--json` output
  shape. Every release carries `cli-surface.json`, generated from carbon's own
  parser (`carbon reference --surface`), and a test fails if the file drifts
  from the binary. carbon-scm.com serves it per release at
  `/cli/surface-X.Y.Z.json`. A removed command or flag, a newly required
  argument, a removed output field or a removed exit code is breaking. Releases
  cut before the file existed (1.11.0 and 2.0.0) report their surface as
  *not recorded*.
- **The Carbon MCP API** between the versions the two releases speak, as
  `carbon api diff --from --to` reports it.
- **The notes** of every release after `--from` up to `--to`, from the release
  cuts' notes.

It exits `3` on any breaking change.

Each command's `--json` shape is declared beside the parser, since the parser
cannot know it: `tool:<name>` is the server tool's result unchanged,
`fields:a,b,c?` an object with those top-level fields (`?` may be absent),
`items:…` an array of them, `none` no JSON. Every command has a declaration. The
end-to-end tests check each command they run with `--json` against its own, and
`json_checked` in the file says which ones they check.

## From source

The latest commit on the GitHub mirror, with Rust 1.89 or later:

```sh
cargo install --locked --git https://github.com/100monkeys-ai/carbon-cli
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
carbon 5.10.0 (Carbon MCP API 5.1.0)
```

After `initialize`, `carbon` reads the Carbon MCP API version the server
implements, its `initialize` answer's `_meta["carbon-scm.com/api"]`, and
compares it with the Carbon MCP API version it speaks. `serverInfo.version`
is the server's own version (Carbon Forge answers its own API version there)
and is never read as the API's; `carbon version --server --json` reports it
as `server.version`, for an extension that checks its vendor's API by it:

| Server advertises | What carbon does |
| --- | --- |
| the same version | proceeds |
| 4.x or 5.x, newer than this `carbon`'s version | warns once on stderr (*`carbon upgrade` installs the newest carbon that speaks it*) and proceeds |
| 4.x or 5.x, older | warns once and proceeds; typed commands still check the server's `tools/list` |
| any other MAJOR | refuses, naming the release that speaks the server's MAJOR and the command that installs it (`carbon upgrade --to X.Y.Z`); `--ignore-version` proceeds anyway, at your own risk |
| no `_meta["carbon-scm.com/api"]`, or not a semantic version | warns once that the server does not advertise a Carbon MCP API version, and proceeds |

This `carbon` accepts servers of two MAJORs, 4.x and 5.x, so you can upgrade it
before your server moves from one to the other. Its commands are those of the
one version it speaks. The release index names every MAJOR a release accepts as
`api_majors`; a release without the field accepts the MAJOR of its
`api_version` alone.

"Once" means once per server and advertised version, not once per command:
carbon remembers the notices it has shown in `<user cache dir>/carbon/version-notices`
(or `$CARBON_CACHE_DIR`), and `--debug` always shows them.

The refusal is meant for agents as much as people. Under `--json`, the error
object on stdout carries a stable code and fields beside the message:

```json
{
  "error": "the server speaks Carbon MCP API 3.0.0, a different major version …",
  "code": "api_major_mismatch",
  "server": "3.0.0",
  "client": "2.1.0",
  "upgrade_to": "3.0.0",
  "command": "carbon upgrade --to 3.0.0"
}
```

When no release speaks the server's MAJOR yet, `upgrade_to` and `command` are
null, and the message says so. `--ignore-version` lets every command proceed,
but a typed command written for another MAJOR may send calls the server
refuses or reads differently.

`carbon version --server` (with no value, the configured server; or
`--server <url>`) and `carbon auth status --check` show both versions.

When a `carbon` release stops speaking to a server MAJOR it used to speak, its
own MAJOR moves too, because a person who upgrades `carbon` before their
server would otherwise be refused by a release whose number said nothing
broke. `carbon` 2.0.0 is the first such release. It speaks Carbon MCP API 2.0.0,
in which `lanes.resolve` requires `computed_against`, and so refuses every 1.x
server unless `--ignore-version` is given. By the test ADR-0011 applied to
1.11.0, that breaks released behaviour (1.11.0 spoke to every 1.x server), so
Jeshua ruled the release 2.0.0 on 2026-12-19 (carbon-scm ADR-0004, Update of
that date). `carbon` 3.0.0 moved its MAJOR by the same rule: it speaks Carbon
MCP API 3.0.0, in which `snapshots.cut` requires `name` and `scope`, and so
refuses every 2.x server unless `--ignore-version` is given. A `carbon`
release that only adds commands or follows a MINOR or
PATCH of the API moves its own MINOR or PATCH.

Releases come only from release cuts. A release is a Carbon cut named by the
bare version, `X.Y.Z`, with no `v`: the cut pushes the tag `nn/X.Y.Z` to the
mirror, and the mirror's
release workflow fails unless the tag's version is the version in
`Cargo.toml`. It then publishes `carbon-scm-cli` `X.Y.Z` to crates.io, unless
that version is already there, builds the binaries, and attaches them with
SHA-256 checksums to a GitHub Release.
