---
title: Working with the record
description: Reading code trees, changing them with explicit operations on lanes, landing, and materializing verified build inputs.
---

Carbon has no working copy. You read the record, you send explicit operations
with an intent to a lane, you land the lane, and when a build needs files on
disk you materialize them: a verified, disposable copy that no command reads
back.

## Reading

```sh
carbon tree get -t repos/app                     # revision, manifest digest, entries
carbon tree get -t repos/app --lane feat/x       # the trunk with the lane's patches, composed now
carbon tree get -t repos/app --cut release-42    # the tree as a cut sealed it
carbon tree grep -t repos/app "fn main" -C 2     # literal search; --regex for a pattern
carbon blob get <sha256> -o out.bin              # a blob's bytes, checked against its digest
carbon lane list --status open
carbon lane diff feat/x                          # what the lane changes against the trunk
carbon lane conflicts feat/x
```

## Lanes

A lane is a named overlay of patches on the trunk. Lanes span the whole
workspace: one lane can patch several trees and pages, and one land is one
changeset.

```sh
carbon lane create feat/x
carbon lane get feat/x
carbon lane approve feat/x --note "reviewed"
carbon lane land feat/x --intent "feat: the thing, and why"
carbon lane abandon feat/x
```

A protected trunk takes no direct writes: every change is a patch on a lane,
and `.landing-rules` can require approvals before a lane lands.

## Patch operations

```sh
carbon patch -t repos/carbon-cli --lane fix/typo --intent "fix: a typo in the help" \
  --replace src/cli.rs --old "teh record" --new "the record" \
  --upsert docs/notes.md=@./notes.md \
  --upsert bin/tool=@./tool --mode bin/tool=100755 \
  --move old/name.rs=new/name.rs \
  --remove stale.txt \
  --dry-run
```

Operations run in the order given; `--replace`, `--old` and `--new` pair up by
position. Text is sent inline; binary content is first stored with
`blobs.put` (at most 4 MiB per upsert). `--ops ops.json` takes
`trees.apply_patch`'s own operation objects instead. `--lane` and `--intent`
are required: every change is a call on a lane.

## Materialize

```sh
export CARBON_WORKSPACE=<uuid> CARBON_TREE=repos/carbon-scm-site
carbon materialize --cut v1 ./build --json > build.receipt.json && (cd build && npm ci && npm run build)
```

`materialize` pages through `trees.materialize`, downloads each signed URL
(without the bearer token, which only ever goes to the MCP endpoint), checks
each entry's SHA-256 and size, and recomputes the manifest digest. Files keep
their mode (`100755` executable); a `120000` entry becomes a symlink to its
target (written last); a `160000` submodule link is skipped with a note unless
`--recurse`. It stages next to `<dir>` and places the result only when all of
it verified; on any mismatch nothing is placed and the exit status is `3`. A
non-empty `<dir>` is refused unless `--replace`. It writes no marker file:
`--json` prints a receipt (the record's entries, without URLs) you may keep
anywhere you like.
