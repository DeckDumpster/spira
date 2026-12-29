# state-store-sqlite

`state-store-sqlite` is the storage engine of the control store: the `Backend` trait of
[`state-store`](../state-store/README.md) implemented on SQLite, plus everything that keeps that one file healthy
and recoverable (checkpointing, day files for high-volume keys, background drains, an on-disk change log, the
off-box shipper, restore and its drill). It exists so the contract's rules run on a durable, single-host store
with bounded read time and a bounded write-ahead log. It is a library. [`spira-lc`](../spira-lc/README.md) opens
it and is the only process that serves from it; `spira-runtime` uses its shipper's upload half. It calls
`state-store` for the trait and the history ring, `runtime` for clock and filesystem ports, `spira-otel` for
gauges and `spira-config` for one key. The group is described in [Stores](../docs/components/stores.md).

## Interface

Library entry points:

| Item | Use |
|---|---|
| `SqliteBackend::open(path, Options)` | Opens or creates the store. `Options::default()` is the serving configuration; `Options::offline()` is for a private copy being restored or verified (no jump, no outbox, no day files, a ten-minute read limit). |
| `impl Backend for SqliteBackend` | Everything `Contract` needs: snapshot reads, indexed ranges, `commit`, the watch log, `compact`, usage and file reports. |
| `snapshot_to(dest)` | A compacted copy of the whole store, day files folded in; returns the revision it holds. |
| `outbox_log`, `outbox_release`, `outbox_mains`, `drop_outbox` | The shipper's source of commits and its release of shipped ones. |
| `jumps`, `jump` | Recorded head jumps, and replaying one during a restore. |
| `bulk_load`, `import_as_stored` | Load an empty store as one revision, or with another store's rows exactly as stored. |
| `checkpoint`, `restart_wal_now`, `set_max_read_ms`, `pragmas`, `schema_migrations` | Operational handles used by the serving process and tests. |
| `durability::ship::{Shipper, Snapshotter, drain, drain_kind}` | Stage revision runs and snapshots; upload what is queued. |
| `durability::put::{Put, Dest, Uploader, S3Creds}` | The put-only destination: `file://<dir>` or `s3://<bucket>/<prefix>/`. |
| `durability::restore::{restore, plan, replay}` | Build a store from a snapshot and the runs after it. |
| `durability::drill::{drill, render}` | Restore the newest local snapshot and prove the result. |
| `durability::dolt::{ship, newest_manifest, assemble}` | The same put-only discipline for a Dolt store's backup directory. |
| `compact::compact(path)` | Convert a stopped store's main file to incremental auto-vacuum, once. |

Configuration: the crate itself reads `SPIRA_LC_BACKUP_PART_BYTES` (multipart part size) and, for an S3
destination, `AWS_ACCESS_KEY_ID`, `AWS_SECRET_ACCESS_KEY`, `AWS_DEFAULT_REGION` or `AWS_REGION`, optional
`AWS_SESSION_TOKEN` and `AWS_ENDPOINT_URL_S3` from the environment. Every other setting arrives through
`Options` and `ShipConfig` from the caller.

Metrics pushed by the checkpointer thread when given a sink: `spira_state_store_uncheckpointed_commits`,
`spira_state_store_wal_bytes`, and the counters `spira_state_store_wal_resets_completed`, `…_resets_given_up`,
`…_forced_resets` and `…_forced_given_up`.

## State it owns

Beside the main file `<store>` the backend is the only writer of:

| Path | Format |
|---|---|
| `<store>` | SQLite, write-ahead-log mode. Table `latest` holds one row per live key (key, revisions, value, version) with generated, indexed columns for `data.state`, `metadata.expiresAt`, `data.opened_at`, a fact's kind and time, and an imported history entry's `seq`. `owner_refs` indexes `(owner, key)`. `meta` holds `head`, drain cursors and the `ask_since` fill's mark. `jumps` records revisions that were never used. `PRAGMA user_version` counts applied schema migrations. |
| `<store>-wal`, `<store>-shm` | SQLite's write-ahead log and its index. |
| `<store>.lock` | An advisory lock file held for the life of the handle: the exclusive opener. |
| `<stem>.receipts-<YYYY-MM-DD>.db` | Day files for `requests/` keys; today's and yesterday's are kept. |
| `<stem>.events-<YYYY-MM-DD>.db` | Day files for `events/` keys; fifteen days are kept. Each day file is its own SQLite database with one `rows` table. |
| `<store>.outbox/<first main>.seg` | The change log for the shipper: checksummed records, one per commit, in segments of about 4 MiB. |

The shipper owns its directory (`ShipConfig::dir`): the marks `start`, `staged`, `shipped`; `queue/revlog/` and
`queue/snapshot/` for staged objects; `sent/revlog/` and `sent/snapshot/` for local copies of what was uploaded;
`queue/sum/` and `sent/sum/` for each snapshot's SHA-256, under the snapshot's name; `daily`, the UTC day of the
newest snapshot set apart; `snapshot.partial`, `last-snapshot` and `last-snapshot-rev`.

## How it works

**Open.** `open` takes the opener lock (a second opener in any process is refused), sets write-ahead-log mode
with `synchronous=NORMAL` and SQLite's own auto-checkpoint off, creates the schema and applies the migrations the
file lacks. It opens existing day files, removes any day-file row above the head (a commit that never finished),
retires day files behind their family's mark, opens the outbox, and then jumps the head by 1,000 and records the
jump in `jumps` under a full sync. The jump exists because `NORMAL` may lose the last commits to a power cut:
opening past anything the previous process could have issued means no revision a client was handed is issued
twice. The history ring starts empty with its floor at the head the file held, so reads and watches below that
are `TooOld`. Four reader connections (query-only), one writer connection, a checkpointer thread and, when asked
for, a drain thread are started.

**Reads.** A read takes a pooled reader, passes the read gate, opens a deferred transaction and runs at the
head it finds. Each reader has a deadline `max_read_ms` (100 by default) enforced by a progress handler every
1,000 virtual-machine steps and by checks between rows; a read past it ends with an error whose text starts
`read ended: held past max_read_ms`. A read at the head is a range of `latest` or of one of its indexes. A read
below the head is the same range corrected by the history ring. Keys under `requests/` and `events/` are looked
up in their day files, newest day first, and merged into ranges that reach those prefixes.

**Commit.** A commit takes the writer, checks the head is the expected one, and in order: writes the batch's
receipt and event rows to today's day files; updates `latest` and `owner_refs` and the `head` in an open
transaction on the main file; appends the commit to the outbox; pushes it onto the history ring; and commits
the main transaction. The head moves only with the main commit. If the main commit fails, the ring entry, the
outbox record and the day-file rows are taken back; if a day file cannot take its rows back, every later commit
is refused until the store is reopened, which trims it. A row in a day file is written once and never
overwritten.

**Checkpointing.** A commit only counts itself and wakes the checkpointer. The thread runs a passive checkpoint
every 250 commits and restarts (truncates) the log when it reaches half the line of 8 MiB. A restart never waits
for a reader while holding the writer: it tries, and if a reader blocks it, takes the read gate so no new read
starts and retries between commits. Below the line it gives up after 50 ms and tries again a second later; past
the line it holds the gate until every read in flight has ended or `max_read_ms` has passed. The log is thereby
bounded by the line plus the commits of one read limit.

**Drains.** Work a commit leaves for later runs on the writer in small steps: deleting receipts and events
still in the main file once they are past their retention, deleting rows of the unused `versions` table, and
returning free pages to the filesystem. Each step aims to hold the writer under 100 ms, sizes its batch from how
long the last one took, and yields to a waiting commit, except that after eight yields in a row one pass runs
regardless. With `drain_on_own_thread` the drains run on their own thread; otherwise each commit runs one pass
inline. A pass that holds the writer 500 ms or more in total is reported in one line.

**Off-box copy.** `Shipper::tick` stages the commits after the last staged revision as one run (from the
outbox, at most `max_mains` transactions, including any recorded jump), uploads what is queued oldest first,
stops at the first refusal so the retry is the same object, releases shipped commits from the outbox, and prunes
local copies to the two newest snapshots and the runs after the older. A run is one object named
`revlog/<from>-<to>` whose header carries the SHA-256 of its body. A `Snapshotter` takes the scheduled snapshot
on its own thread. When the outbox no longer reaches back to the last staged revision, the shipper takes a
snapshot at once and resumes runs after it. `drain` opens no store, so a second process may do the uploading
for a shipper opened with `open_staging`. Uploads are single signed `PUT` requests (multipart above 5 GiB)
under fixed names; nothing lists, reads or deletes the destination. Each key puts its kind ahead of the
destination's prefix (`hourly`, `daily`, `latest` and the `-chain` kinds for sums and runs), and the first
snapshot of a UTC day is also uploaded as that day's and as the latest one.

**Restore and drill.** `restore` copies a snapshot, opens it offline, checks that the runs after its revision
leave no gap, and replays each transaction as the backend commit of its own revision, re-recording jumps. It
never overwrites its output and leaves it whole or absent. `restore_latest` restores the latest snapshot's one
object, checked against the SHA-256 in its first line. `restore_from` reads a directory holding `snapshot/`,
`sum/` and `revlog/`: it takes the newest snapshot, refuses one whose sum is missing or differs, and restores it with
the runs there. `drill` runs `restore_from` over `sent/`, then folds the audited writes of those runs onto a
second copy of the snapshot and requires the restored store to hold exactly the fold. Keys under `telemetry/`
and expired keys are excluded by name and counted.

**Schema.** A store that has applied more migrations than the binary knows is refused. After open, records
under an `Ask` hold that lack `ask_since` are filled from their history, because that needs the day files and
cannot be a SQL migration. The fill runs once: it is marked in `meta` in its own transaction, and later opens
scan nothing, so the ids it could not fill are logged only then. `bulk_load` and `import_as_stored` clear the
mark.

## How it fails

| Message or error | Trigger | What clears it |
|---|---|---|
| `<store> is already open` | A second opener while a handle lives. | Stop the other process. |
| `journal_mode is <x>, not wal` | The filesystem cannot provide write-ahead-log mode. | Move the store. |
| `the store has applied N schema migrations; this binary knows M` | An older binary on a newer store. | Run the newer release. |
| `rows above the head N could not be removed` | A day file could not be trimmed at open. | Repair or remove that day file. |
| `Stale` | The head moved since the batch was planned. | The contract plans again. |
| `… rows above the head could not be removed after a failed commit; reopen the store` | A failed commit left day-file rows it could not take back. | Restart the serving process. |
| `<key>: a filed row is written once` | A put over an existing receipt or event. | A contract bug; not retried. |
| `read ended: held past max_read_ms (…)` | A read outlived its limit, or waited at the gate behind a forced restart. | Retry; narrow the read. |
| `TooOld` from a read, the log or `outbox_log` | The revision is below the ring's floor, or the outbox has a gap. | List again; the shipper snapshots. |
| `sqlite-checkpoint: <store>: …` on stderr | A checkpoint failed; printed once per distinct text, repeated hourly. | Retried every second. |
| `the store's head H is behind revision S, which <dir> already staged` | The ship directory belongs to another history, for example after a restore. | Move the directory aside and ship under a new destination prefix. |
| `gap: revisions A..=B are in no run` | A restore is missing a run. | Fetch the missing object. |
| `<out> exists; a restore never overwrites` / `… a backup never overwrites` | The output path exists. | Choose a new path. |
| `drill FAILED` with `mismatch` lines | The restored copy differs from the fold. | Investigate before trusting the backup. |

## How it is tested

Unit tests sit in each module and use temporary directories, `VirtualClock`, and the probe hooks in `Options`
(`read_probe`, `dated_read_probe`, `commit_probe`, `drain_probe`) to hold or slow a reader, a commit or a drain.
`tests/conformance_sqlite.rs` runs every conformance scenario on a fresh file together with the backend's own
primitives (checkpoints, forced restarts, day files, indexes, jumps). `tests/durability.rs` runs the off-box copy
end to end on real files: signed uploads to a recording HTTP listener on loopback, the outbox, a restore from
the uploaded objects, the drill, and a shipper crashed at each filesystem call in turn on a simulated disk. The
migrations are tested against a store of production shape with a bound on how long each may take. Not covered:
a real object store, and power loss on real hardware.
