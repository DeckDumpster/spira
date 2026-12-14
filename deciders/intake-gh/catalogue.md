### `intake.gh` (f)

**Trigger:** Wakes on an issue delivery (`forge.changed`) and on `planning/` and `lifecycle/`; no period. Reads GitHub on a delivery, on the first ask after the observe starts, and on a due it arms: the rate-limit reset, the 3 h deferral alarm, or one of five doubling retries of a failed read (a carried-open number no answer settled among them)

**Reads:** The store's GitHub refs and the lifecycle rows of a reopened issue's beads, as facts; in the observe, open issues of each registered repository through the forge, the page cache on disk, git config, the registry; the world halt

**Writes or publishes:** Work beads for trusted issues, untrusted records for the rest, a seen note, the close of a promoted untrusted record, an operator digest mail, an operator mail for an unverifiable author; retained topic `issue/<repo>/<n>` per issue transition; conditions on `watch/intake.gh/<repo>` and `/all`

**Library:** `gh-intake`

**On failure:** A halted world decides nothing. A refused or failed filing is held as a condition from the next pass until the store shows the reference or the issue closes; a content-door refusal does not fail the effect. A repository with no `existing-issues` choice is held as a condition and not read. A run with no forge token fails the probe. A read still failing after its retries is held as a condition until a delivery reads it. A lost publish is asked again.
