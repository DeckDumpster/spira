### `claim-count` (CORE)

**Trigger:** Store change under `lifecycle/`, `readiness/` only

**Reads:** Live rows at or past their fourth builder claim, with how each earlier session ended

**Writes or publishes:** Condition on `watch/claim-count/<id>`

**Library:** `decider` (the scheduler reads the live list and hands it over)

**On failure:** Reports only; facts the scheduler could not fetch leave what is held and the next wake reads again.
