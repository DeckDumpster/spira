#### `flow.watch` (CORE)

**Trigger:** No period. Wakes on `lifecycle/`, `planning/`, the bead-stage checkpoint, the `slots` samples, `world/state` and its backstop; arms a deadline for the instant a parked hold falls due. Looks are at least `SPIRA_RUNTIME_RECONCILER_BACKSTOP_SECS` apart

**Reads:** The lifecycle log and live rows, and the planning content of the live beads

**Writes or publishes:** The `bead-stage` and `backlog` series

**Library:** the `flow.watch` decider (`deciders/flow.watch`); the observe writes through `reconciler-flow` and `tsd-lifecycle-export`

**On failure:** A look that fails is taken again at the next wake or the backstop
