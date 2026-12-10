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

`src/lib.rs` is the decision; `src/runtime_watch.rs` holds the pin readers, the upstream parsers and
the pass, over the `World` seam. The row's runners in `tasks-watch` read git and the upstreams, file
the bump, push the metrics and append the log.
