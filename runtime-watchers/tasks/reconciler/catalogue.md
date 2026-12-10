#### `reconciler` (CORE)

**Trigger:** a pass runs on a change a row declares; a backstop pass (`Duty::Backstop`) when no pass of any cause has run for `SPIRA_RUNTIME_RECONCILER_BACKSTOP_SECS`, which finds what a lost event hid; wakes on `lifecycle/`, `readiness/`, `batches/`, `planning/`, `gates/`

**Reads:** The rows' own observations

**Writes or publishes:** Each row's step; emits `call.wanted` for the reconciler rune

**Library:** `reconciler`, `reconciler-engine`

**On failure:** The task keeps no state of its own; a pass that fails is asked again on the next wake.

#### `reconciler` (CORE), the row engine it hosts

**Trigger:** A change under a prefix, file or forge kind a registered row declares, the end of a unit a row reads, and the task's backstop period, which runs every row

**Reads:** The row engine's record under `reconciler/rows/`, through `spira-lc`

**Writes or publishes:** A row's own step, and an incident for a gap its steps do not close

**Library:** `reconciler_engine::table`

**On failure:** The pass fails and the next wake retries it; the record is read again at the next start
