### `supersede-duty` (CORE)

**Trigger:** Store change under `lifecycle/`, `readiness/` only

**Reads:** Every manual hold that is a supersede request, with its successor's state

**Writes or publishes:** Supersedes the bead when the successor landed, lifts the hold otherwise (`supersede-duty.act`); condition on `watch/supersede-duty/<id>`

**Library:** none (store through `World`)

**On failure:** The outcome of each act comes back to the handler and is reported; a failed act leaves the request standing.
