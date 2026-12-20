### `cr-cadence` (CORE)

**Trigger:** No period. A change to the review records under the run directory; arms the next review's due epoch, the instant a live review turns stale, and a bounded, doubling backoff after a failed open; a move of a landing ref

**Reads:** The scheduled code reviews and the epoch the next is due

**Writes or publishes:** Stages the next review the morning after the last closes; republishes open reviews when a landing changes their code; conditions on `watch/cr-cadence/cr-<n>` (stale review) and `/all` (opening or republishing failed); an event on `/event` when one is staged

**Library:** `deciders::cr_cadence` (the decider); `cr` for the records the observe reads

**On failure:** A failed open is held as a condition and retried a few times, the wait doubling; after that the next change to the records looks again.
