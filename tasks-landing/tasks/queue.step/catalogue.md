### `queue.step` (a)

**Trigger:** 120 s; early wake on `batches/`, `lifecycle/`; `batch.settle_wanted`; `unit.ran` of its judgement leg

**Reads:** Per `queue` and `queue.local` repository: the open batch, its pull request and check status from the forge, the standing publish record

**Writes or publishes:** Lands a green batch, closes its beads, pushes, closes or reruns pull requests, cancels runs, ejects a red member, runs the judgement leg as a unit, files a fix-forward bug, notifies by mail, writes queue records; publishes the retained topic `pr/<repo>/<n>` for a batch pull request right after reading it (opened, failed with the failing checks, green, merged, closed; only on a change); emits `queue.step.cut_wanted` and `queue.step.publish_wanted`

**Library:** `queue`, `forge`

**On failure:** A busy repository is skipped, not failed. The land is compare-and-set on the batch state. A run is rerun at most once. A batch the Concierge claimed is left alone.
