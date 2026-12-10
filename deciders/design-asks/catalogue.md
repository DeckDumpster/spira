### `design-asks` (CORE)

**Trigger:** Cadence `SPIRA_RUNTIME_DESIGN_ASKS_SECS`; early wake on `planning/`, `lifecycle/`, the wiki's design directories and every mailbox

**Reads:** Open asks and the beads held on an ask (store), design pages in draft or review, the mail of held asks and the end of a store restart (`design-asks.observe` of `worker-host`)

**Writes or publishes:** Condition on `watch/design-asks/all` while a page has no ask or the pages cannot be listed

**Library:** `deciders` (the decision and the message); `worker-host` (the read)

**On failure:** Being unable to list the pages or read the ask store is itself the condition; a read refused inside a store restart changes nothing and is asked again when the restart is over.
