### `takeover-end` (CORE)

**Trigger:** A change under `lifecycle/`, and its own wake every two minutes

**Reads:** The live lifecycle rows and the `liveness.read` fact of `source-disk`: whether each takeover owner's session is gone

**Writes or publishes:** For a takeover whose owner is gone, one `TakeoverEnd` event and a note (`store.call`)

**Library:** `decider`, `sentinel-rows`, `sentinel-wire`

**On failure:** A source that did not answer decides nothing; an event that lost the version race is refused by the store and the next turn reads the row again.
