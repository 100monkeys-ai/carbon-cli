---
title: Shipping
description: From a landed lane to a sealed cut, a rendered git phenotype, a push, and the deploys it starts, with carbon archive publish --wait.
---

Publishing is explicit (spec chapter 7): a land does not cut, a cut does not
render, and a render does not push. Each step below is one command:

```sh
carbon lane create feat/x
carbon patch -t repos/app --lane feat/x --intent "feat: ..." --upsert src/a.rs=@src/a.rs
carbon materialize -t repos/app --lane feat/x /tmp/app && (cd /tmp/app && make test)
carbon lane land feat/x --intent "feat: ..."
carbon cut release-42
carbon archive publish --cut release-42 --wait repos/app repos/site
```

`archive publish` renders the cut for each tree (main moves fast-forward and
the tree gets the tag `nn/<cut>`), queues each push, and with `--wait` follows
every tree's GitHub Actions runs until they finish. It prints each run's
change of state as it happens, then one table per tree, and exits 1 if any
run failed (with the run's URL), if a cut shows no runs within
`--no-runs-grace` (default 3m), or if `--timeout` (default 30m) passes.
`--interval` sets how often it reads (default 5s). `archive push --wait` does
the same for a push already rendered. `archive deploy-status [--cut c] [--wait]`
only reads, and without `--cut` it picks the newest cut rendered for the tree.
With `--json`, the watch prints `{"deploys": [...], "success": bool}`.

## Reading a deploy later

```sh
carbon archive deploy-status -t repos/app                 # the newest rendered cut
carbon archive deploy-status -t repos/app --cut release-42 --wait
carbon archive verify -t repos/app                        # re-render from empty and compare
```

`archive verify` answers `identical`, `unrendered` or `conflict`, and exits
`3` on a conflict.
