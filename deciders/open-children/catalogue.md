### `open-children` (CORE)

**Trigger:** A change under `lifecycle/` or `planning/`, and its own wake every two minutes

**Reads:** The live lifecycle rows and the open content rows

**Writes or publishes:** `sentinel-pass.content_label` to add or remove the open-children label

**Library:** `decider`

**On failure:** Rows that could not be read change no label; the next wake reads again.
