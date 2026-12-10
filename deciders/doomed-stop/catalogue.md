### `doomed-stop` (CORE)

**Trigger:** A change under `lifecycle/`, and its own wake every two minutes

**Reads:** The live lifecycle rows

**Writes or publishes:** `sentinel-act.stop_doomed` for each builder stacked on a prerequisite at a tip found red

**Library:** `decider`

**On failure:** Rows that could not be read stop nothing; the next wake reads again.
