### `queue-stranded-runs` (CORE)

**Trigger:** A `forge.changed` job delivery, which arms or disarms a deadline; the earliest deadline due; its own wake at the reconciler backstop

**Reads:** `source-reconciler.stranded.read` for the repositories whose deadline is due

**Writes or publishes:** `reconciler.forge.rerun` of one run, run by `source-reconciler`; an incident `reconciler:queue-stranded-runs`

**Library:** `decider`

**On failure:** A stranded read that fails keeps the deadlines it was asked about, so the next wake reads them again; a source that is down steps nothing.
