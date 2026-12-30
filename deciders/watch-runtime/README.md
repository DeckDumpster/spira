# watch.runtime

Files a bump when a registered repository pins a Rust, Node or Python release that upstream no longer
supports. Each wake asks the observe for each repository's pin files at its base ref, the files
naming each pin, and the upstream support tables (curl); on its answer, with the store's live beads
(`list --live`, a declared read), the pass in `src/runtime_watch.rs` files one bump for each
repository and runtime unless one is in the ledger or live, at most ten a turn, and pushes the turn's
metrics and a `cannot check` line for each pin it could not judge. End of life is judged at the
turn's time. A filing that succeeded records its bead in the ledger. The next wake is the start of
the day the earliest pinned release line not yet past its end reaches it; the row's declared poll,
every six hours, is what notices the upstream tables moving.

The same wake files the weekly upgrade jobs (`src/upgrade.rs`): for each `<repository>:<kind>` in
`SPIRA_UPGRADES` that is registered, one job when none is open and the carried deadline has come, the
deadline being a week after the last job of that kind landed (the job's row, read by id, says so) and
absent for a pair that has never had one. A dropped job sets none. The `packages` command is the one the
repository declares in `.spira/upgrade.toml` (the observe reads it); a repository declaring none gets a log
line instead of a job. A job names the update command and
that the tests judge it; it is filed through `file_bump` with its kind.

`src/lib.rs` is the decision; `src/runtime_watch.rs` holds the pin readers, the upstream parsers and
the pass, over the `World` seam. `worker-github` reads git and the upstreams, files the bump, pushes the
metrics and appends the log.
