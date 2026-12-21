# store-persist

`store-persist` keeps a Dolt data directory that lives in RAM durable. The planning store, the Dolt SQL server
that holds bead content, can be served from a RAM-backed filesystem for speed; this program maintains a copy
of every database on disk, restores the RAM directory from that copy before the server starts, and bounds how
much a power cut can lose. It is a program with a small library behind it. It is started by the units
`dolt-beads.service` and `dolt-persist.service`, runs the `dolt` program and, for one maintenance step,
`spira-lc`. No crate depends on it. The group is described in [Stores](../docs/components/stores.md).

## Interface

The program is `store-persist <verb>`:

| Verb | What it does |
|---|---|
| `restore` | Before the server starts: copies each database in the durable copy that the data directory lacks into the data directory. |
| `pass` | One incremental copy of every database through the running server. `--offline` does it with the server stopped. |
| `run` | The daemon: a pass every interval, plus upkeep. |
| `gc --full` | A full collection of every live database, now, through the running server. |
| `drop-tracking` | Once, after a fresh off-box backup: deletes every remote-tracking reference, collects in full, rebuilds the copy, and on success switches the drop on for the daily upkeep. |
| `seed --from <dir>` | Builds the durable copy for the first time from a stopped data directory. |
| `age` | Prints how long ago the newest finished pass began, pushes it as a gauge, and exits 1 past the bound. |
| `note-stop` | The unit's stop step: when systemd's `$SERVICE_RESULT` is `oom-kill`, pushes the gauge `spira_store_oom_kill`. |
| `check-config` | Resolves the configuration and exits. |

| Exit | Meaning |
|---|---|
| 0 | Done. |
| 1 | The verb failed, or `age` is past its bound. |
| 2 | Usage or configuration error. |

Units: `dolt-beads.service` runs `store-persist restore` before the server and `store-persist pass --offline`
after it stops (and `note-stop` before that), and allows 900 seconds for the start because a restore copies the whole store;
`dolt-persist.service` runs `store-persist run` and is installed only when
`SPIRA_DOLT_DURABLE` is set.

The unit's two serve steps need no persist config: `serve-prepare` derives the config Dolt is given and clears
a stale socket (it also sets `archive_level` to 0 in the operator's config, the one thing it
changes there), and `await-socket` holds the start until Dolt binds that socket. It fails as soon as the process
systemd names in `MAINPID` exits, and refuses to wait when it is named none.

| Config key | Meaning |
|---|---|
| `SPIRA_DOLT_DATA` | The data directory the server serves. |
| `SPIRA_DOLT_DURABLE` | The durable copy's directory. Empty means the data directory is itself on disk and every verb is a no-op. |
| `SPIRA_DOLT_PERSIST_INTERVAL_SECS` | Seconds between passes. |
| `SPIRA_DOLT_PERSIST_MAX_LAG_SECS` | The bound `age` judges by; must exceed the interval. |
| `SPIRA_DOLT_PERSIST_COMPACT_PCT` | Size of the copy, as a percentage of the data, past which it is rebuilt; at least 100. |
| `SPIRA_DOLT_PERSIST_GC_INTERVAL_SECS` | Seconds between online garbage collections; 0 disables. |
| `SPIRA_DOLT_PERSIST_HISTORY_KEEP` | Commits of history kept by the daily squash; 0 keeps all, 1 is refused. |
| `SPIRA_DOLT_TMP_PRESSURE_PCT`, `SPIRA_DOLT_TMP_TTL` | When the server's temporary directory is pruned. |
| `SPIRA_RUN`, `SPIRA_METRICS_ENDPOINT` | Where the failure log goes; where the gauge is pushed. |

The gauge is `spira_store_persist_lag_seconds`, labelled `component=store-persist`. `run` pushes it after every pass,
failed or not, once a pass has ever finished; `age` pushes it too.

## The server's memory

`dolt-beads.service` tells the server to stay under `SPIRA_DOLT_MEM_LIMIT_MIB` (`GOMEMLIMIT`) and has the kernel
kill it at `SPIRA_DOLT_MEM_MAX_MIB` (`MemoryMax`). The kill counts everything charged to the unit, the store's
files in a RAM-backed directory included, so the gap between the two must exceed them. An online collection is
the heavy moment: it holds several times the store's size, and a target below that makes it thrash, not shrink.
`worker-host` pushes the parts and both limits (`spira_store_memory_bytes`, `spira_store_memory_limit_bytes`).

## State it owns

Under the durable directory `<durable>/`:

| Path | Contents |
|---|---|
| `db/<database>` | A Dolt backup of one database. |
| `meta/root` | The server's configuration file and privilege directory. |
| `meta/db/<database>` | The database's `repo_state.json` and `config.json`. |
| `git-remote-cache/<database>` | The server's remote cache, kept on disk and linked into the data directory. |
| `compact/` | Scratch for rebuilding a copy. |
| `persist.state` | `start_ms`, `finish_ms` and the database list of the newest finished pass. |
| `upkeep.state` | `last_gc_ms` and `last_compact_ms`. |
| `store-persist.id` | The marker that the copy was seeded. |
| `LOCK` | An advisory lock: one `store-persist` writes the copy at a time. |

It also writes `<data>/.dolt/store-persist/` (staging during a restore) and appends upkeep failures to
`<run>/dolt-collect.log`.

## How it works

**Why RAM.** Dolt syncs its chunk journal to disk on every transaction commit. On a disk that builds keep busy
each of those synchronous writes is slow, and every store call waits on one. On a RAM-backed filesystem the
sync costs nothing, and the disk writes that make the store durable are made by the backup, off the serving
path.

**No swap.** A RAM-backed filesystem can be pushed out to swap, and a restarted server then stalls reading it
back. The mount therefore carries `noswap`, on its `/etc/fstab` line, which the operator writes (no program
here creates the mount):

```
tmpfs <SPIRA_DOLT_DATA> tmpfs size=<size>,mode=0700,uid=<uid>,gid=<gid>,noatime,noswap 0 0
```

`noswap` cannot be turned on by a remount, only by a fresh mount. Files that cannot be swapped count against
`MemoryMax` in RAM. `doctor` reports a RAM-backed data directory whose mount lacks `noswap`, unless
`dolt-beads.service` has `MemorySwapMax=0`; that setting alone does not cover files a previous server process
left behind.

**The guarantee.** Every write the server committed before the start of a finished pass is in the durable
copy. A power cut therefore loses at most the writes since the newest finished pass began, which `age`
measures: at most one interval plus the duration of the pass in flight. `age` turns the bound into an alarm; a
saturated disk can still make a pass late.

**Why a backup.** The copy is made with Dolt's backup sync because a backup carries working sets as well as
branches and tags. Most writes to this store are transactions that are never made into Dolt commits, so they
exist only in a working set, and a mechanism that copies commits would miss them. A sync is incremental (it
copies the chunks the copy lacks) and runs in its own session inside the server, so serving sessions do not
wait on it. Dolt writes a file backup so that a crash mid-sync leaves the previous manifest and the table files
it names, which is why one copy per database is enough.

**Pass.** A pass lists the databases in the data directory (each child holding a Dolt manifest) and, for each,
asks Dolt to sync a backup to `file://<durable>/db/<database>`. Online, the request goes through the running
server as its local superuser: the port and secret come from the server's own info file, the secret travels in
an environment variable and the statement on standard input, so neither appears in a command line. The pass
goes over TCP because `dolt` run inside a database directory opens the store itself when no server answers,
and would then hold the lock a restarting server needs. An
incremental pass skips a database that has no file newer than the last pass's start, less one second. The
small metadata files are copied by writing a temporary file, syncing it and renaming it. `persist.state` is
written at the end of every pass, and synced to disk only when the pass changed something.

**Restore.** Restore runs before the server and refuses if a server is live. For each database in the copy
that the data directory lacks, it copies the backup's files and the saved metadata into a staging directory,
opens the staged database with no server as a check, and renames it into place. The copy is a plain file copy,
not a Dolt backup restore, which would walk every chunk. Staging is under `<data>/.dolt/store-persist/` because
the server serves every direct child of the data directory, dot-named ones included, but not nested ones. A
database already present is newer than its copy and is kept as it is. A copy with no `repo_state.json` is
refused, since the database would have no head. Restore also puts back the server configuration and the
privilege files where they are missing, and links the remote cache to its place on disk; the cache stays on
disk because the server never reads it while serving and it can be larger than the store.

**Seed.** Seed builds the copy from a stopped directory and writes the marker. Every other verb refuses a
durable directory without the marker, so an empty or foreign directory is never taken for a copy.

**The daemon.** `run` makes a pass every interval. Once a day it compacts: it squashes each database's history
to the configured depth (on a side branch, by cherry-picking the kept commits, then a soft reset), collects
garbage, and, when a copy has grown past the configured percentage of its data, rebuilds the copy beside
itself and exchanges the two directories atomically. Between those it runs the online garbage collection on
its own interval and, every 60 s, prunes the server's temporary directory: largest entries first under space
pressure, and stale entries no process holds open otherwise. The squash is recorded as a `store-squash`
operation.

**The squash.** History is bounded because commit history, not the rows at the head, is what holds the store's
space, and garbage collection cannot remove a commit that is still reachable. With a depth of `keep`, the log
afterwards holds `keep + 1` commits: the root, one base that stands for everything squashed, and the newest
`keep - 1`. The rewrite is built on a side branch and never on the served branch, whose working set holds the
store's uncommitted writes. The side branch is cut at the newest commit to be squashed and soft-reset to the
root, so no squashed commit is replayed and an old schema change cannot stop it. A kept commit that cannot be
cherry-picked becomes the new cut point, which keeps fewer commits. Commits that land during the build are
picked onto the side branch, and the served branch is then soft-reset onto it under the lock; a soft reset
leaves the working set alone, so a commit that slips in at the last moment leaves the log but not the data. A
full garbage collection follows and the durable copy is rebuilt whatever its size, because a rewritten history
shares no chunks with the old copy. A failed squash is abandoned and leaves the log as it was.

A remote-tracking branch keeps everything it last saw reachable, however short `main`'s log is, and a collection's
memory follows what is reachable. The daily upkeep leaves them alone until `store-persist drop-tracking` has run
once without a failure; from then on it deletes them all (the remotes stay configured), then collects in full and
rebuilds the copy as after a squash, whatever `keep` is. A failed drop is an upkeep failure and the collection
still runs. A push or fetch brings them back until the next upkeep.

**The rebuild.** A backup never sheds a chunk the live store has collected, so a copy only grows until it is
rebuilt. The new copy is synced beside the old one without the lock, synced again under the lock to catch up,
and the two directories are exchanged in one rename, so there is no moment without a copy. The times of the
last collection and the last daily upkeep are kept in `upkeep.state`, so a restart of the daemon does not reset
either schedule.

## How it fails

| Refusal | Trigger | What clears it |
|---|---|---|
| The copy is not seeded | No `store-persist.id` in the durable directory. | `store-persist seed --from <dir>` with the server stopped. |
| Already seeded | `seed` on a directory that has the marker. | Nothing to do, or choose another directory. |
| A server is live | `restore` or `pass --offline` while the server runs. | Stop the server. |
| No live server | An online `pass` with no server. | Start it, or use `--offline`. |
| The copy holds databases the data directory does not serve | A pass would leave a copy nobody updates. | Restore them, or remove them from the copy deliberately. |
| The server's configuration names another data directory | The restored configuration and `SPIRA_DOLT_DATA` disagree. | Correct one of them. |
| The data directory is RAM-backed and `SPIRA_DOLT_DURABLE` is empty | Running with no durable copy at all. | Set the key and seed. |
| A configuration error naming its key | A value out of range, for example a lag bound not above the interval. | Fix the key; `check-config` verifies. |
| The copy of a database has no `repo_state.json` | `restore` would produce a database with no head. | Repair the copy's `meta/db/<database>` or restore that database from another backup. |
| A path exists in the data directory but is not a Dolt database | `restore` will not write a database over it. | Move it away. |
| `age` exits 1 | No pass has finished within the bound. | Read `<run>/dolt-collect.log` and the daemon's log. |

A pass stops at the first database that fails to sync and writes no `persist.state`, so the pass does not
count as finished and `age` keeps growing. A failed upkeep step is appended to `<run>/dolt-collect.log`, at
most once a day for the same failure.

## How it is tested

Unit tests in `src/tests.rs` run every verb in temporary directories against fake `Dolt` and `Clock` ports, and
`src/history.rs` tests the squash against a stub SQL port. The integration test `tests/history_real_dolt.rs`
runs the squash against a real `dolt` on `PATH`. `probe/probe.sh` is a measurement script for fixture servers
and is not part of any suite. Not covered by tests: a real RAM-backed mount and a real power cut.
