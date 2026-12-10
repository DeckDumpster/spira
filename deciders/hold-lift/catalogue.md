### `hold-lift` (CORE)

**Trigger:** Store change under `lifecycle/`; the reconciler backstop

**Reads:** The live `wait` holds, and the lifecycle history of each held bead, one a turn

**Writes or publishes:** `spira-lc unhold <bead> wait` for the first elapsed wait; an incident `reconciler:hold-lift` for a gap its steps do not close

**Library:** `decider`

**On failure:** A read the store could not answer leaves the sweep where it stands and the next wake reads again.
