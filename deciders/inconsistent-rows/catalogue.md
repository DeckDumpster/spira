### `inconsistent-rows` (CORE)

**Trigger:** A change under `lifecycle/`, and its own wake every two minutes

**Reads:** The live lifecycle rows

**Writes or publishes:** Nothing: the rows whose holder and state disagree are its carried state

**Library:** `decider`

**On failure:** Rows that could not be read leave what is carried as it was; the next wake reads again.
