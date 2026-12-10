### `readiness-dependents` (CORE)

**Trigger:** Store change under `lifecycle/` only; `SPIRA_RUNTIME_READINESS_DEPENDENTS_SECS` as the minimum gap

**Reads:** Which records had an event since the carried store revision

**Writes or publishes:** Has the readiness of the changed records and of those that wait on or descend from them judged and published again, a `store.call` of `republish-dependents` for each hundred; moves the carried revision

**Library:** `decider` (the scheduler reads the store and runs the calls)

**On failure:** The revision moves only after every call succeeded, so a failed or timed-out look or judgement is asked again after the interval.
