### `sift` (a)

**Trigger:** 60 s; early wake on `lifecycle/`, `planning/`, `batches/`

**Reads:** Per repository whose land mode is `queue` or `queue.local`: submitted and certified rows, the open round, branch tips, and per candidate the merge result, patch id, stack and identity diff from git

**Writes or publishes:** Fetches the base; writes an evidence note then a send-back (`GateRed`), a recorded pass (`Sifted`), or a supersede of a duplicate; emits `work.submitted` to the batchers for each passed bead

**Library:** `sift`

**On failure:** A failed fetch refuses that repository's pass. A send-back waits until its note landed; a failed note holds the bead instead. Send-backs are capped at three per bead; a conflict is never counted. Store writes are compare-and-set, so a moved bead fails harmlessly.
