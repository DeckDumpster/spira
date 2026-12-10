### `overrides` (CORE)

**Trigger:** Its files at start; the land leg's end on `unit/<name>/ran`; cadence `SPIRA_RUNTIME_OVERRIDES_SECS` as a backstop

**Reads:** The declared override files under `SPIRA_OVERRIDES`; a change to one, or to a config layer, also wakes it

**Writes or publishes:** Runs the overrides apply pass, which holds each unlanded override in place and retires those whose bead landed; condition on `watch/overrides/all` while it fails

**Library:** none (child script, run by `worker-host`)

**On failure:** With no override declared, or nothing the pass reads changed since the last success, it starts nothing. A failure is held as a condition until a pass succeeds.
