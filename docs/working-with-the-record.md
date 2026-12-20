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
carbon lane review feat/x
carbon lane approve feat/x --note "reviewed"
carbon lane land feat/x --intent "feat: the thing, and why"
carbon lane abandon feat/x
```

A protected trunk takes no direct writes: every change is a patch on a lane,
and `.landing-rules` can require approvals before a lane lands.

### Path rules

A workspace's `.path-rules` page holds uniqueness rules over path names, such
as "no two migrations share a number" (carbon-scm ADR-0012):

```markdown
| tree | glob | key | rule |
| --- | --- | --- | --- |
| repos/app | db/migrations/*.sql | `^db/migrations/(\d{4})_` | unique |
```

A lane that adds a path whose key the trunk already holds has a rule conflict.
It refuses the landing just as a conflict does. Another open lane taking the
same key is a rule warning, which refuses nothing. `carbon patch`,
`carbon lane get`, `carbon lane conflicts`, `carbon lane review` and
`carbon lane land --dry-run` print each one as a `rule conflict:` or
`rule warning:` line naming both paths. Rename the path to a free key to clear
the conflict. A server that predates path rules sends neither, and nothing is
printed.

### A lane has no fork point

A git branch is tied to the commit it forked from. A lane is not: each patch
records the trunk's hash of what it touches when it is stored, and composes
against the trunk as it stands now. A `--replace` carries its own anchor, so
another lane landing a change to the anchored text makes it a conflict. A patch
written after the trunk moved was written against the new code, because a
lane's view is live.

When the trunk moves under a patch that still applies, that is a note, not a
conflict. `carbon lane review` shows each one with the changesets that moved
it, their intents, and the trunk's diff, so a reviewer sees what another lane
changed under this one, and why (carbon-scm ADR-0007):

```sh
carbon lane review feat/x           # conflicts, and what moved under each patch
carbon lane review feat/x --no-diff
```

`carbon lane get` counts them (`moved_count`), and `carbon lane land` says so
before it lands. A workspace that wants them seen before landing uses
landing rules: an approval binds to the lane's composition hash, which any
trunk move under the lane changes, so it must be given again.

### Resolving a conflict

A patch is in conflict when the trunk has changed an entry it writes since it
was stored. `carbon lane conflicts` names the patch and each entry in
conflict. `carbon lane resolve` answers it with a new patch that rewrites only
the entries it names, computed against a trunk revision you give. Every other
entry of the old patch is carried unchanged, `--drop` takes one out of it, and
the old patch stays on the lane.

```sh
carbon lane conflicts feat/x                     # each patch in conflict: its id, base_revision_id, entries, and why
carbon lane resolve <patch-id> --computed-against 8188 \
  --replace src/lib.rs --old "fn x" --new "fn y" --note "kept both changes"
```

The resolution is refused when the trunk changed an entry it writes after
`--computed-against`. `--upsert`, `--remove` and `--drop` resolve whole
entries. A server older than Carbon MCP API 3.6.0 takes no `--drop`, and keeps
only the entries a resolution names.

### Land what you tested

Because a lane's view is live, the trunk can move under it between the build
that tested it and its landing; the landing would then write a composition
nobody tested. A landing can name the composition it tested, and is refused
when the lane or the trunk under it has changed since (carbon-scm ADR-0006,
Carbon MCP API 3.4.0). The composition hash covers every live patch of the lane
and every trunk entity they touch: `carbon lane get` shows it as
`composition_hash`.

```sh
carbon materialize -t repos/app --lane feat/x ./app     # records the lane's composition hash
(cd ./app && make test && carbon lane land feat/x --intent "feat: the thing")
```

`carbon materialize --lane` records the hash `trees.materialize` answers in the
copy's marker, with the manifest it verified; a lane written to while its pages
are read writes nothing. `carbon lane land`, run in that copy, sends the hash as
`expected_composition_hash`. If another lane landed in between, the landing is
refused, nothing is written, and the error names the hash the lane is at now
and the changesets that moved the trunk under it (`moved.<i>`):

```text
Lane feat/x is at composition 5d1…, not 9a7…: the lane or the trunk under it changed after the composition you tested. Nothing was written; test the current composition and land it.
```

Materialize again, test, and land from the new copy. After a landing, `carbon
lane land` prints each tree's landed manifest against the one tested. `--expect
<hash>` names the hash yourself, from anywhere; `--no-expect` sends none. Run
outside a copy of the lane, with neither, the landing is sent unchecked and the
CLI says so on standard error, as it does against a server before 3.4.0, which
does not take the hash. `--dry-run` with a hash answers `would_land: false` when
it is stale.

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

A submodule link (mode `160000`) references another tree at a cut
(`tree:<workspace>/<tree>@<cut>`, same instance). `--submodule` writes one, or
points an existing one at another cut; the server resolves the reference and
refuses one you cannot read:

```sh
carbon patch -t repos/app --lane feat/proto --intent "vendor aegis-proto at v2" \
  --submodule vendor/aegis-proto=tree:aegis-architecture/repos/aegis-proto@v2
```

### Uploading a stale copy is refused

`--replace` is anchored and safe whenever you send it. A whole-file `--upsert`,
`--remove` or `--move` is not anchored: uploaded from a copy read before
another lane landed, it would replace that lane's change. So every whole-file
operation names the base it was computed from: the SHA-256 the entry had when
you read it (`expected_entries`, carbon-scm ADR-0006 and Carbon Forge
ADR-0235). `carbon patch` takes it from the marker `carbon materialize`
writes, from `--base <revision>`, or from `--expect`. If the lane now holds
something else, the server refuses the patch, names the path and answers the
hash it holds now; `carbon lane review` shows what changed. Materialize again
and redo the change from what it holds now:

```sh
carbon materialize -t repos/app --lane feat/x ./app      # writes ./app/.carbon/materialized.json
$EDITOR ./app/src/auth.ts
carbon patch -t repos/app --lane feat/x --intent "auth: longer sessions" \
  --upsert src/auth.ts=@./app/src/auth.ts                 # refused if src/auth.ts moved since
carbon patch ... --base 7624                              # a copy with no marker, read at trunk revision 7624
carbon patch ... --expect src/auth.ts=<sha256>|absent     # name the hash yourself
```

After a patch is accepted, the marker records what was written, so editing and
uploading again from the same copy keeps working. The marker keeps each
submodule link's commit and reference apart from the files' hashes; the
server's view holds no hash for a link, so a link is named as null, like an
absence, and `--expect <path>=absent` names either. A whole-file operation that
none of the three covers (a file outside any marked copy, a copy materialized
with `--no-marker` and no `--base`) is refused before anything is sent: there
is no upload without a seen base. `--base` names what the trunk held at that
revision, so an entry your own lane has changed since needs the marker or
`--expect`. The server refuses the same writes in every workspace that has not
turned `require_seen_base` off.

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
non-empty `<dir>` is refused unless `--replace`. It writes one marker,
`.carbon/materialized.json`: the tree, what
was read, each file's SHA-256 and each submodule link's commit and reference,
so that `carbon patch` can refuse an upload
of a stale copy, and, for a lane, its composition hash and the manifest
verified, so that `carbon lane land` lands only what the copy holds. Nothing ever diffs or syncs the directory, and
`carbon seal verify` skips the marker; `--no-marker` leaves it out. Only that
one path is the CLI's: a tree's own `.carbon/` files, such as its pipelines at
`.carbon/pipelines/*.yaml`, are read, verified and uploaded like any other, and
`carbon patch` refuses only `.carbon/materialized.json` itself. When the tree
holds nothing under `.carbon/`, the marker also writes a `.carbon/.gitignore`
of `*` there, which keeps the folder out of git. `--json`
prints a receipt (the record's entries, without URLs) you may keep anywhere you
like.

## Grounding documents

A Carbon Forge workspace and its instance each hold a grounding document, the
text an agent reads first (`carbon ground`). `carbon grounding patch` changes
part of one in place, so a one-line change does not send the whole document:

```sh
carbon -w <workspace uuid> grounding patch --old "Status: Proposed" --new "Status: Implementation"
```

- **One edit or several.** `--old` and `--new` give one edit. `--edits <file>`
  gives a JSON list of `{"old_string", "new_string", "replace_all"?}`, applied
  in order (`-` reads stdin).
- **Each edit must match exactly once**, unless `--replace-all` (or
  `replace_all` in the file) is set. If any edit is missing or matches more
  than once, nothing is written and the error names the edit.
- **Guard against a concurrent write** with `--expected-updated-at <time>`, the
  document's `updatedAt` as `carbon ground --json` showed it. The write is
  refused if the document was written since.
- **`--dry-run`** answers the size and the replacement counts the write would
  leave, and writes nothing.
- **`--instance-document`** patches the instance's document.

The workspace is named by its UUID. Patching needs workspace admin (instance
admin for the instance's document), and the token's tool set must hold
`workspaces.update_grounding` (or `cortex.update_grounding`). A token without
it is told the server does not offer the tool: widen the token's tools in
Carbon Forge, under Settings, API tokens.
