#### `flow.watch` (CORE)

**Trigger:** No period. Wakes on `lifecycle/`, `planning/`, the bead-stage checkpoint, the `slots` samples and `world/state`; arms a deadline for a grace ending and for the instant a reading next changes by time alone. Looks are at least `SPIRA_RUNTIME_RECONCILER_BACKSTOP_SECS` apart, but for a grace ending

**Reads:** Flow series: backlog trend, stage velocity and dwell, round health, idle capacity, sentinel overrun, rework rate

**Writes or publishes:** A `reconciler-status` row per verdict; one mail to the Concierge per confirmed gap

**Library:** the `flow.watch` decider (`deciders/flow.watch`), judging through `reconciler-pure`; the observe reads through `reconciler-flow`

**On failure:** A look that fails is taken again at the next wake or the backstop. A metrics-store outage or a long sentinel pass on an otherwise quiet system is seen at the next wake. Kinds in `SPIRA_RECONCILER_SHADOW_KINDS` are judged but not mailed.
