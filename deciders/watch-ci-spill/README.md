# watch.ci_spill

Holds a condition on `watch/ci-spill-guard/<repo>` while a repository's workflows, at its landing
ref, have a `provision` step whose `spill:` is not `ec2-only`, or while the repository has no
landing ref. `worker-git` reads each repository's landing ref and, only when its sha is not the
one this decider carries as seen, the workflow files at that ref; this decider judges them.

It wakes on a change to the repository map, on a landing ref moving, and a cadence after its
last turn. A repository whose workflows were not read keeps what it held, and a read that failed
changes nothing.
