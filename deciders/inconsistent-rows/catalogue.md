### `inconsistent-rows` (CORE)

**Trigger:** No period. A change under `lifecycle/`

**Reads:** The live lifecycle rows

**Writes or publishes:** Nothing: the rows whose holder and state disagree are its carried state

**Library:** `decider`

**On failure:** Rows that could not be read leave what is carried as it was; the next wake reads again.
