---
title: Offline verification
description: carbon seal verify checks digests, commit trailers, seals and Ed25519 signatures with no network and no token.
---

`carbon seal verify` needs no network and no token:

```sh
# A materialized directory against its receipt (or a saved trees.get answer):
carbon seal verify ./build --manifest-file build.receipt.json
# ... or against a manifest digest:
carbon seal verify ./build --manifest 587393e8...
# A rendered git commit's trailers against the checkout (the mirror's CI does this):
git cat-file commit HEAD > /tmp/commit && carbon seal verify . --commit /tmp/commit
# A seal's bytes, hash and Ed25519 signature:
carbon seal verify --seal-file seal.json --public-key <hex|base64>
```

What it checks, per the specification's chapter 2 (*Content addressing and the
seal*) and chapter 7 (*The git archive*), whose test vectors run in this
crate's test suite:

- blob hashes (R2.4), the canonical manifest text and its digest (R2.7–R2.9);
- a commit's object id, its four `Carbon-*` trailers, `Carbon-Manifest` against
  the directory's manifest digest, and its `tree` against the directory's git
  tree id (R7.1–R7.6);
- a revision or changeset (`nn-seal/1`, `nn-seal/2`) or snapshot seal's canonical
  bytes and seal hash (R2.1, R2.11, R2.12, R2.20 to R2.22b, R2.23), a tree seal's
  `content_hash` against the manifest, `Carbon-Seal` against the seal hash, and
  an Ed25519 signature over the seal bytes with the key id rule (R2.18).

What it does **not** verify yet, and says so in its output:

- the signing key itself: `carbon` ships no public key and fetches none, so a
  signature is verified only against a `--public-key` you obtained out of band;
- `Carbon-Seal` without the revision's seal fields: offline, the CLI holds no
  record to rebuild them from (pass `--seal-file`);
- a whole revision chain (R2.24–R2.27): that walks the record, so use
  `carbon call chain.verify` against the server;
- `.carbon/perspective.json`'s seal: not yet specified for clients; the file is
  checked as an ordinary file;
- submodule content (`160000`), which is not on disk to check.

`carbon archive verify` asks the server to re-render the archive from empty and
compare it with its caches (`archives.verify`); it exits `3` on a conflict.
