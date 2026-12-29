### `sift` (a)

**Trigger:** 60 s; early wake on `lifecycle/`, `planning/`, `batches/`

**Reads:** The submitted and certified rows (a declared store read); then, in the observe request and per repository whose land mode is `queue` or `queue.local`: the open round, branch tips, stacks and content rows, and per candidate the trial merge result, patch id, stack and identity diff from git

**Writes or publishes:** Records failed git steps (a note on each item, one message to the Concierge for those stopped); writes an evidence note then a send-back (`GateRed`), a recorded pass (`Sifted`), or a supersede of a duplicate; emits `work.submitted` to the batchers for each passed bead

**Library:** `deciders::sift` (the decision); `sift` (git, identity and the machine the decider's table is held to)

**On failure:** A failed git step records no pass, red or send-back: it is noted on the item, tried once more, then stopped until `<run>/sift/faults.json` is removed. A failed fetch is such a step for every item of the repository. A send-back waits until its note landed; a failed note holds the send-back instead. A write that fails or goes unanswered is asked for again a cadence later. Send-backs are capped at three per bead; a conflict is never counted. Store writes are compare-and-set, so a moved bead fails harmlessly.
