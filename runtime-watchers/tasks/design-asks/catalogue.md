#### `design-asks` (CORE)

**Trigger:** Cadence `SPIRA_RUNTIME_DESIGN_ASKS_SECS`; early wake on `planning/`, `lifecycle/`

**Reads:** Design pages in draft or review, and the text of every open ask, through `worker-host`

**Writes or publishes:** Condition on `watch/design-asks/all` while a page has no ask or the pages cannot be listed

**Library:** none

**On failure:** Being unable to list the pages is itself the condition.
