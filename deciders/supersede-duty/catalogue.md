### `supersede-duty` (CORE)

**Trigger:** Store change under `lifecycle/`, `readiness/` only

**Reads:** Every manual hold that is a supersede request, and the states of its successors

**Writes or publishes:** Supersedes the item when the successor landed, lifts the hold otherwise (an item holding an operator ask is superseded only once the ask is answered), then the bd-side supersede and the evidence note, each a `store.call`; condition on `watch/supersede-duty/<id>`

**Library:** `decider` (the scheduler reads the store and runs the calls)

**On failure:** A failed write is reported once on its topic as "will retry" and is written again at the next look; a supersede refused because the item already became terminal reports nothing.
