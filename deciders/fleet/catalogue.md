### `fleet` (CORE)

**Trigger:** Store change under `lifecycle/` or `readiness/`; the reconciler backstop

**Reads:** The claim view's judged-claimable beads that some rune takes, which also looks at `locks/lifecycle/` (a WORKING blocker's lease) and `planning/` (the watermark its plan rows are held under) without waking on either; the live dwarf count, asked of the host program (`unit.live_dwarves`)

**Writes or publishes:** `call.wanted` with `{"rune":"reconciler"}` on the sentinel-call stream when live dwarves are below what the claimable work and `SPIRA_MAX_LIVE_DWARVES` allow; an incident `reconciler:fleet` for a gap its steps do not close

**Library:** `decider`

**On failure:** A live count the host program did not deliver, or a claim view that cannot be read, takes no step and is handed to an incident once it has stood past `SPIRA_RECONCILER_GRACE_SECS`; the next wake reads again.
