### `intake.gh` (f)

**Trigger:** Wakes on an issue delivery (`forge.changed`) and on `planning/` and `lifecycle/`; no period. Dues it arms: the rate-limit reset, the 3 h deferral alarm, a failed or refused filing or read, a carried-open number no answer settled

**Reads:** The store's GitHub refs, as a fact; in the observe, open issues of each registered repository through the forge, the page cache on disk, git config, the registry and the lifecycle rows of the beads of a reopened issue; the world halt

**Writes or publishes:** Work beads for trusted issues, untrusted records for the rest, a seen note, the close of a promoted untrusted record, an operator digest mail, an operator mail for an unverifiable author; retained topic `issue/<repo>/<n>` per issue transition; conditions on `watch/intake.gh/<repo>` and `/all`

**Library:** `gh-intake`

**On failure:** A halted world decides nothing. A refused or failed filing is held as a condition from the next pass until the store shows the reference or the issue closes; a content-door refusal does not fail the effect. A repository with no `existing-issues` choice is held as a condition and not read. A run with no forge token fails the probe. A lost publish is asked again.
