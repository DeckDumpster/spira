### `cr-cadence` (CORE)

**Trigger:** Cadence `SPIRA_RUNTIME_CR_CADENCE_SECS`

**Reads:** The scheduled code reviews and the epoch the next is due

**Writes or publishes:** Stages the next review the morning after the last closes; conditions on `watch/cr-cadence/cr-<n>` (stale review) and `/all` (opening failed); an event on `/event` when one is staged

**Library:** `deciders::cr_cadence` (the decider); `cr` for the records the observe reads

**On failure:** A failed open is held as a condition and retried on a later tick.
