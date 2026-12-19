# lc.ship

Uploads the control store's backup. lc-serve stages revision runs and snapshots under
`SPIRA_LC_SHIP_DIR/queue/`; an object staged there wakes the task, which asks `worker-housekeeping`
what each kind holds (nothing is asked of a store with no `SPIRA_LC_BACKUP_URL`). A kind with
objects queued and no drain in flight is drained, as its own request, oldest first, stopping at
the first refusal so a retry is the same object. Any answer returns the kind to idle, and a drain
asked longer ago than its deadline counts as idle, so a lost answer cannot wedge it. A failed or
timed-out drain is asked again a cadence later. The carry is kept in memory only. `src/lib.rs` is
the decision; the runners in `worker-housekeeping` do the uploads and write `last-drain.json`.
`spira-runtime check-config` lists every task, then refuses (exit 1, no `ok` line) an `s3://` destination whose credentials its environment lacks.
