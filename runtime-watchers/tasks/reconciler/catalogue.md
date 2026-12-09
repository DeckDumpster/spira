#### `reconciler` (CORE)

**Trigger:** a pass runs on a change a row declares; a backstop pass (`Duty::Backstop`) when no pass of any cause has run for `SPIRA_RUNTIME_RECONCILER_BACKSTOP_SECS`, which finds what a lost event hid, free disk and untagged images included; wakes on `lifecycle/`, `readiness/`, `batches/`, `planning/`, `gates/`; a `forge.changed` job delivery, whose queued kind arms a deadline `SPIRA_STRANDED_RUNNER_MIN_AGE` later and whose started or completed kind disarms it

**Reads:** The rows' own observations

**Writes or publishes:** Each row's step; emits `call.wanted` for the reconciler rune

**Library:** `reconciler`, `reconciler-engine`

**On failure:** What the pass remembers, the armed deadlines included, is journaled only when it changes. The stranded-run check reads the forge only for a repository whose deadline has fallen due; a pass caused by anything else reads nothing for it.

#### `reconciler` (CORE), the row engine it hosts

**Trigger:** A change under a prefix, file or forge kind a registered row declares, the end of a unit a row reads, and the task's backstop period, which runs every row

**Reads:** The row engine's record under `reconciler/rows/`, through `spira-lc`

**Writes or publishes:** A row's own step, and an incident for a gap its steps do not close

**Library:** `reconciler_engine::table`

**On failure:** The pass fails and the next wake retries it; the record is read again at the next start
