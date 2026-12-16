### `skuld-drafts`

**Trigger:** Store change under `lifecycle/`, `planning/` only; one minute as the minimum gap, and a wake a minute after a filing that was not answered, and at the deadline of an unrecorded source-check pass filing

**Reads:** The chains of redrafts (`content list`, only while a request holds `gaps`). Each bead with an event since the carried store revision, and each request already held: its lifecycle state, then, for each DONE one, its title, priority, labels and draft dispositions (`content show`, a read of the request's own)

**Depends lines:** For a matched request whose lines name an id or a reference, `spira-lc skuld-depends`; a draft waits, named on the line, until every reference resolves

**Writes or publishes:** Condition on `watch/skuld-drafts/<request>` while the request is DONE with a draft neither filed nor declined; the line says where the source check stands: not in force on an install that does not roster it, awaited and OVERDUE after `SPIRA_SOURCE_CHECK_DEADLINE_SECS`, or `gaps` with the ledger's failing rows. Before the third round of a count with `gaps` it files the redraft request and declines the drafts it replaces (`work skuld-redraft`, `work skuld-decline`); a request with a redraft is released, and the third round of a count with `gaps` (a count starts at the origin or at a redraft the Concierge files) raises one ask (`work ask`), to the Concierge for an issue-sourced request and to the operator otherwise. Where the check has no objection it files the drafts and applies the replacements (`work skuld-file`, `work skuld-amend`), and says what it did once on `watch/skuld-drafts/event`

**Library:** `decider`, with `drafts` for what became of each draft

**On failure:** The first look takes the head as its baseline and fixes the cutoff before which a DONE request is left alone; a request that cannot be read keeps its condition, and one that was not held keeps the revision from moving past it.
