### `red-tracker-close` (CORE)

**Trigger:** A change under `lifecycle/` or `planning/`, and its own wake every two minutes

**Reads:** The live lifecycle rows, the open content rows and the rows by id of the fixes the live rows lack

**Writes or publishes:** One close for each red tracker whose every fix landed (`store.call`)

**Library:** `decider`, `sentinel-pure`, `sentinel-rows`, `sentinel-wire`

**On failure:** Anything that could not be read decides nothing and leaves what is carried; the next turn reads again.
