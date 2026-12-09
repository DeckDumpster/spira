#### `hold-sweep` (CORE)

**Trigger:** A change under `lifecycle/`, `readiness/`, `planning/`, a `spira/` branch ref or a diagnosing agent's verdict file (`locks/lifecycle/`, `history/`, `deliveries/` and `asks/` are looks and wake nothing), or the earliest time it armed for a standing hold

**Reads:** The holds, their mailboxes and the diagnosis verdicts

**Writes or publishes:** Lifts, nudges and files for held beads through `spira-lc`; the sweep's events and log; the last-run record `hold-sweep.json`

**Library:** `reconciler`, `reconciler-engine`

**On failure:** A sweep that cannot read its inputs records that and acts on nothing.
