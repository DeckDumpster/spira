### `lc-orphans` (CORE)

**Trigger:** Store change under `lifecycle/`, `batches/` or `deliveries/`; the reconciler backstop

**Reads:** The store's dry run of `requeue-orphans`: the beads IN_DELIVERY that no open batch names (one with a delivery live outside a round is left out), and the round of each, which also looks at `locks/lifecycle/` and `locks/round/` without waking on either; which of those rounds have a live leg or pass scope, asked of the host program (`unit.live_rounds`)

**Bound:** a round that never began is taken apart once it is older than `SPIRA_BATCHER_ORPHAN_REDRIVE_SECS` plus two minutes, so the batcher decides it first

**Writes or publishes:** `spira-lc requeue-orphans --actor reconciler --apply --only <first orphan>` with `--live-round <batch>` for each round that is live or whose liveness was not delivered; an incident `reconciler:lc-orphans` for a gap its steps do not close

**Library:** `decider`

**On failure:** A dry run that is not readable applies nothing and is handed to an incident once it has stood past `SPIRA_RECONCILER_GRACE_SECS`; a round whose liveness the host program did not deliver is spared.
