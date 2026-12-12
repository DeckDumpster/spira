#### `inbox-backlog` (CORE)

**Trigger:** A sampler of 300 s, or the moment a row's oldest actionable line reaches `SPIRA_NOTIFY_AGE`

**Reads:** Every active watcher row's line count, read cursor and unread lines, from the `rows` fact of `source-watchers`, the program the scheduler hosts over a local socket (its facts are declared in `source-watchers/program.json`)

**Writes or publishes:** An offer of each stale row to `inbox-sop`; then, for what no standard procedure handled, one operator ask of the backlog, stamped with its fingerprint once the ask is accepted

**Library:** `deciders` (the decision); `watcher-pure` (the ask's words); `source-watchers` (the read and the ask)

**On failure:** A program that exited or did not answer in 5 s fails that message by name; nothing is asked and the next look is a period later. An ask that was refused leaves the stamp unset, so the next pass asks again.
