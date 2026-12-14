# Contributing to carbon

Thank you for wanting to improve `carbon`.

## The GitHub repository is a mirror: do not open pull requests there

The source of record for this CLI is the Carbon SCM code tree
`repos/carbon-cli` in the `carbon-scm` workspace. The GitHub repository
`100monkeys-ai/carbon-cli` is rendered from it, byte for byte, each time a cut
is pushed; nobody commits to it, and `main` only moves when Carbon pushes. A
pull request opened on GitHub cannot be merged: it would be overwritten by the
next push. (ADR-0003 D2, D3.)

Issues are welcome on GitHub: bug reports, questions and proposals.

## How a change arrives

Changes arrive through Carbon, as calls against the record:

1. **Fork the tree** into a workspace you can write, or ask for access to the
   workspace, and open a lane:

   ```sh
   carbon -w <your workspace> tree fork repos/carbon-cli --upstream-workspace carbon-scm
   carbon -w <your workspace> lane create fix/<topic>
   ```

   From a fork, ask for the change upstream once the lane passes the check
   (step 4): `carbon clearance request fix/<topic> --upstream --title "<what>"`.
   Running `carbon clearance request fix/<topic> --upstream` again pushes what
   the lane changed since, and `carbon tree sync repos/carbon-cli` brings a
   newer upstream cut into the fork as a lane.
2. **Make the change as explicit operations with an intent**, on the lane:

   ```sh
   carbon patch -t repos/carbon-cli --lane fix/<topic> --intent "fix: <why>" \
     --replace src/cli.rs --old "..." --new "..."
   ```

   Write the intent as the changeset's message: start with `feat`, `fix`,
   `docs`, `chore` or `revert`, so `cuts.notes` groups it.
3. **Or bring a patch**: a maintainer can import a `git format-patch` or
   unified diff onto a lane with `lanes.import_patch`. Attach it to an issue.
4. **Check the lane** the way CI does (ADR-0003 D4):

   ```sh
   carbon materialize --lane fix/<topic> ./check
   cd check && cargo fmt --check && cargo clippy --all-targets -- -D warnings && cargo test
   ```

5. A maintainer reviews the lane (`carbon lane diff fix/<topic>`), the check
   approves it, and it lands (`carbon lane land`). The next cut pushes it to
   the mirror.

## Ground rules

- `carbon` is a client of the record, never a working copy (ADR-0002 D1): no
  command may clone, check out, track or sync a local tree, or read back what
  it wrote.
- The workspace is explicit on every call (D3); never add a call to
  `me.set_current_workspace`.
- A credential is never an argument, never printed, never written to a plain
  file (D4).
- Cryptographic formats come from the specification
  (`carbon-scm/content-addressing-and-seal`, `carbon-scm/git-archive`); add its
  test vectors with any change to them. Do not invent formats.
- No test reaches the network: use the mock server in `tests/common`.
- The version in `Cargo.toml` is the CLI's own and moves only in the lane
  before a release cut. The Carbon MCP API version it speaks, `mcp_api_version!`
  in `src/lib.rs`, moves only with `api/catalog.json`, when the server's
  surface changes.

By contributing you agree that your contribution is licensed under the Apache
License 2.0.
