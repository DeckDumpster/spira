#### `watch.ci_spill` (e)

**Trigger:** 900 s; early wake on a change to the repository map and on a landing ref moving

**Reads:** Each registered repository's landing ref and, when its sha moved since the last pass, the `.github/workflows` files at that ref, through git in `worker-git`

**Writes or publishes:** Condition on `watch/ci-spill-guard/<repo>` while a workflow's `provision` step has no `spill: ec2-only`, or the repository has no landing ref

**Library:** `deciders` (the decision); `worker-git` (the read)

**On failure:** A repository whose root does not exist is left out of the pass. A pass where no sha moved reads no workflow and emits nothing. A read that failed changes nothing.
