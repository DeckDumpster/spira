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
| `seed --from <dir>` | Builds the durable copy for the first time from a stopped data directory. |
| `age` | Prints how long ago the newest finished pass began, pushes it as a gauge, and exits 1 past the bound. |
| `check-config` | Resolves the configuration and exits. |

| Exit | Meaning |
|---|---|
| 0 | Done. |
| 1 | The verb failed, or `age` is past its bound. |
| 2 | Usage or configuration error. |

Units: `dolt-beads.service` runs `store-persist restore` before the server and `store-persist pass --offline`
after it stops; `dolt-persist.service` runs `store-persist run` and is installed only when
`SPIRA_DOLT_DURABLE` is set.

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

The gauge is `spira_store_persist_lag_seconds`.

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

**The guarantee.** Every write the server committed before the start of a finished pass is in the durable
copy. A power cut therefore loses at most the writes since the newest finished pass began, which `age`
measures.

**Pass.** A pass lists the databases in the data directory (each child holding a Dolt manifest) and, for each,
asks Dolt to sync a backup to `file://<durable>/db/<database>`. Online, the request goes through the running
server as its local superuser: the port and secret come from the server's own info file, the secret travels in
an environment variable and the statement on standard input, so neither appears in a command line. An
incremental pass skips a database that has no file newer than the last pass's start, less one second. The
small metadata files are copied by writing a temporary file, syncing it and renaming it. `persist.state` is
written at the end of every pass, and synced to disk only when the pass changed something.

**Restore.** Restore runs before the server and refuses if a server is live. For each database in the copy
that the data directory lacks, it restores into a staging directory, checks that the restored database's hash
is the copy's, and renames it into place. A database already present is kept as it is. It then restores the
server configuration and privilege directory and links the remote cache to its place on disk.

**Seed.** Seed builds the copy from a stopped directory and writes the marker. Every other verb refuses a
durable directory without the marker, so an empty or foreign directory is never taken for a copy.

**The daemon.** `run` makes a pass every interval. Once a day it compacts: it squashes each database's history
to the configured depth (on a side branch, by cherry-picking the kept commits, then a soft reset), collects
garbage, and, when a copy has grown past the configured percentage of its data, rebuilds the copy beside
itself and exchanges the two directories atomically. Between those it runs the online garbage collection on
its own interval and, every 60 s, prunes the server's temporary directory: largest entries first under space
pressure, and stale entries no process holds open otherwise. The squash is recorded as a `store-squash`
operation.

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
| `age` exits 1 | No pass has finished within the bound. | Read `<run>/dolt-collect.log` and the daemon's log. |

A pass stops at the first database that fails to sync and writes no `persist.state`, so the pass does not
count as finished and `age` keeps growing. A failed upkeep step is appended to `<run>/dolt-collect.log`, at
most once a day for the same failure.

## How it is tested

Unit tests in `src/tests.rs` run every verb in temporary directories against fake `Dolt` and `Clock` ports, and
`src/history.rs` tests the squash against a stub SQL port. The integration test `tests/history_real_dolt.rs`
runs the squash against a real `dolt` on `PATH`. `probe/probe.sh` is a measurement script for fixture servers
and is not part of any suite. Not covered by tests: a real RAM-backed mount and a real power cut.
