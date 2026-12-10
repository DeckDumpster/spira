# rowless-beads-check

Raises `incident:lifecycle-rowless-beads` (priority 0) once open beads with no lifecycle row have
stood for the sustain window: no builder can claim such a bead. The condition names up to the cap
of them and clears, closing the beads it filed, once a sweep finds none.

The decider plans each sweep. The first, and one each full-sweep interval, is full: every live
bead. Between them a sweep looks only at beads created since the last check (less two minutes for
clock skew) and at those the last sweep found missing.

`source-disk` makes the store calls (`rowless.read`): it reads the planning watermark, lists the
open beads the plan names unless the watermark has not moved since the last sweep, adds the
carried ones and asks `list --ids` which of them have a row. A store that did not answer raises
and clears nothing. It reads `SPIRA_ROWLESS_CAP` (20), `SPIRA_ROWLESS_SUSTAIN_SECS` (300) and
`SPIRA_ROWLESS_FULL_SWEEP_SECS` (3600) from its environment and passes them back in the reading;
the full-sweep interval reaches the next plan through the carry.

Keys: `SPIRA_CONDITIONS_MAX_FILE`.

Carries the conditions it has standing and the last sweep (when the last full sweep and the last
check were, the watermark it read and the beads found missing): what the sentinel kept in
`rowless.state`. A sweep that moved only its check time is not journaled; a restart that reads an
older one only looks further back.
