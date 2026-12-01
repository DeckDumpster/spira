# Store compaction runbook

How to compact the control store's main file. Each entry gives its commands, then **Success**
and **If it fails**.

Set these before you copy a command: `STORE` (the value of `SPIRA_LC_STORE_PATH`), `RUN`
(`SPIRA_RUN`), `TRIAL` (a scratch directory on the store's own disk, never the rounds' disk),
and `REV` (the revision of the newest local snapshot, the newest name under
`$RUN/lc-ship/sent/snapshot/`).

## Compaction

A main file built before incremental auto-vacuum keeps its free pages: deleted rows leave them
in the file and `reclaim_pages` skips a file that is not incremental. `spira-lc
admin-store-compact --store <main file>` rewrites the stopped main file once with
`auto_vacuum=INCREMENTAL`; after it the per-commit reclaim gives pages back while the store
serves. Snapshots are written incremental, so a restore keeps the property. Day files are not
touched. It prints one JSON report: `bytes_before`, `free_bytes_before`, `bytes_after`,
`free_bytes_after`, `auto_vacuum`, `wal_bytes_before` and `elapsed_ms`, or `{"compact": "refused", ...}`. Exit 0
is done, 3 is refused, 2 is usage.

Trial on a copy, with the store running:

```sh
mkdir -p "$TRIAL"
rsync --bwlimit=100000 "$RUN/lc-ship/sent/snapshot/$REV" "$TRIAL/old.db"
sha256sum "$TRIAL/old.db" | cut -d' ' -f1 | diff -wB - "$RUN/lc-ship/sent/sum/$REV"
spira-lc admin-store-compact --store "$TRIAL/old.db" | tee "$TRIAL/report.json"
rm -r "$TRIAL"
```

VACUUM writes a temporary copy of the live data, so the store's disk needs that much free
space (`df` the directory of `$STORE`) before the stop. The downtime is the trial's `elapsed_ms` plus the stop and start. Record it where the stop is
scheduled. Then, announcing the stop first:

```sh
world store-maintenance --owner "$USER" --why "store compaction" -- spira-lc admin-store-compact --store "$STORE"
spira-lc store-usage --file
```

**Success:** `auto_vacuum` is 2, `free_bytes_after` is 0 and `bytes_after` is about the live size;
on later days `free_bytes` stays near 0 while the drains run.
**If it fails:** `the store is open` means a service is still up; stop it and run again. A
refusal naming the `-wal` means another process has the file open: find it with
`fuser "$STORE"`, stop it, and run again. A refusal writes nothing, so the file is as it was.
