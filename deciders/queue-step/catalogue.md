### `queue.step` (a)

**Trigger:** 120 s; early wake on `batches/`, `lifecycle/`; `batch.settle_wanted`; `unit.ran` of its judgement or settling leg

**Reads:** Per `queue` and `queue.local` repository: the open batch, its pull request and check status from the forge, the standing publish record

**Writes or publishes:** Lands a green batch, closes its beads, pushes, closes or reruns pull requests, starts CI on a batch whose forge listed no run, cancels a stuck run, settles a green batch the forge was asked to merge and has not, cancels runs, ejects a red member, runs the judgement leg as a unit, files a fix-forward bug, notifies by mail, writes queue records; publishes the retained topic `pr/<repo>/<n>` for a batch pull request right after reading it (opened, failed with the failing checks, green, merged, closed; only on a change); emits `queue.step.cut_wanted` and `queue.step.publish_wanted`

**Library:** `queue`, `forge`

**On failure:** A wait that outlasts its bound (`SPIRA_QUEUE_WAIT_ACT_SEC`, or the stuck-run rule for a run in progress) is acted on once; an action that fails sends no mail, and the rule `spira-forge-batch-wait-stuck` pages. A busy repository is skipped, not failed. The land is compare-and-set on the batch state. A merged batch is settled when the leg that reconciles or sweeps it exits 0; a failed one is run again with the failed-read backoff while the batch is open. A look at an open batch that keeps failing is never given up: past the fifth failure it is taken again every sixteen minutes. A run is rerun at most once. A batch the Concierge claimed is left alone.
