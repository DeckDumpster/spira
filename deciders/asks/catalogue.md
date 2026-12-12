### `asks` (CORE)

**Trigger:** No period. Wakes on `planning/` and `lifecycle/`

**Reads:** Open asks and the states of the items they name (which also looks at `locks/lifecycle/`, a WORKING item's lease, without waking on it)

**Writes or publishes:** Condition on `watch/asks/<ask>-<hash>`; closes nothing

**Library:** `deciders` (the decision)

**On failure:** A read that failed changes nothing and the conditions already held stay.
