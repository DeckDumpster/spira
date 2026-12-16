# rowless-beads-check

Sweeps for open beads with no lifecycle row: no builder can claim such a bead. It raises nothing;
the `spira-rowless-items` rule reads the count each sweep's read pushes
(`spira_rowless_open_items`).

The decider plans each sweep. The first, and one each full-sweep interval, is full: every live
bead. Between them a sweep looks only at beads created since the last check (less two minutes for
clock skew) and at those the last sweep found missing.

`source-disk` makes the store calls (`rowless.read`): it reads the planning watermark, lists the
open beads the plan names unless the watermark has not moved since the last sweep, adds the
carried ones and asks `list --ids` which of them have a row. A store that did not answer keeps the
last sweep. It reads `SPIRA_ROWLESS_SUSTAIN_SECS` (300) and
`SPIRA_ROWLESS_FULL_SWEEP_SECS` (3600) from its environment and passes them back in the reading;
the full-sweep interval reaches the next plan through the carry.

A bead found missing is swept again once, the sustain window after it was first seen, so a row
written meanwhile leaves the pushed count with no further event.

Keys: `SPIRA_CONDITIONS_MAX_FILE`.

Carries the last sweep (when the last full sweep and the last check were, the watermark it read and
the beads found missing). A sweep that moved only its check time is not journaled; a restart that
reads an older one only looks further back.
