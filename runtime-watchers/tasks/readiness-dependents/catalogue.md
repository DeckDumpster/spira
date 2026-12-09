### `readiness-dependents` (CORE)

**Trigger:** Store change under `lifecycle/` only; cadence `SPIRA_RUNTIME_READINESS_DEPENDENTS_SECS` as the minimum gap

**Reads:** Which records had an event since the carried store revision

**Writes or publishes:** Has the readiness of their dependents judged again; moves the carried revision

**Library:** `spira-store` (through `World`)

**On failure:** The revision moves only after the judging succeeded, so a failed pass is asked again.
