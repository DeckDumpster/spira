# cockpit-collect

`cockpit-collect` is the collector behind the operator's surfaces. It is a library of probes, each of which
reads one aspect of the system (live dwarves, the round in flight, the queue, rate limits, drift, mail) and
returns a list of `KEY=value` pairs, plus the tier machinery that runs groups of probes under timeouts and
merges their answers into one snapshot file, `<run>/cockpit.env`. The scheduler (`spira-runtime`) links the
library and calls it from three tier tasks; nothing else writes the snapshot. A small command-line program
over the same library runs a probe or a whole pass by hand. It reads through `spira-store`, `store-view`,
`dwarf`, `queue`, `tsd`, `strand`, `mail` and `runtime`, and it updates the status-line files of `ctx-meter`.

## Interface

Program `cockpit-collect`:

| Verb | Effect |
|---|---|
| (none), `once` | Run every probe serially and print the result. Never writes `cockpit.env` |
| `probe <name>` | Run one probe and print its keys |
| `history` | Append one row to the history file from the snapshot already on disk, running no probe, and print the file's path and row count |
| `sweep-temps` | Remove `.cockpit.*` temporary files left in the run directory by a crashed publish |
| `metrics <reap.log> <dwarf-ledger.log> [hours]` | Print counts derived from two log files over a window (default 24 hours) |
| `sparklines` | Read history rows on standard input and print sparkline keys |
| `check-config` | Verify that the configuration this program needs resolves |

Probe names accepted by `probe` and by the tiers: `now`, `core`, `core_detail`, `slots`, `admission`, `tsd`,
`unsent`, `queue`, `round`, `inflight`, `goodput`, `reachable`, `well`, `repo_labels`, `livelock`,
`dup_refs`, `strands`, `ratelim`, `sops`, `statute`, `drift`, `mail`, `czar_triggers`, `hel`.

Library entry points:

| Function | Caller | Purpose |
|---|---|---|
| `tiers::observe(probes)` | The scheduler's tier tasks | Run the named probes concurrently, each within its own timeout; return one `Fragment` per probe |
| `tiers::publish(run, status_root, tier, kv)` | The tier tasks' publish effect | Write the tier's keys and re-merge every tier into `cockpit.env` |
| `tiers::published`, `tiers::keep_status_alive`, `tiers::slots_sample` | The tier tasks | Presence check, status-line upkeep, and the `slots` time-series row |
| `probes::run(name, cfg)`, `probes::full_pass`, `probes::render` | The tiers and the CLI | One probe, the serial pass, and `KEY=value` rendering |
| `probes::Cfg::pinned()` | Long-lived callers | The probe configuration, loaded once per process |
| `probes::set_units` | The scheduler | Hand the probes a unit manager so they ask it instead of starting a program |

The scheduler's three tiers and their probes (cadence is in each task's name):

| Tier task | Probes |
|---|---|
| `cockpit-tier-5s` | `now`, `round`, `inflight`, and the ops document's fast group |
| `cockpit-tier-60s` | `slots`, `reachable`, `tsd`, `admission`, `well`, `repo_labels`, `strands`, `ratelim`, `core`, `queue`, `mail`, `goodput`, and the ops document's slow group |
| `cockpit-tier-600s` | `livelock`, `drift`, `core_detail`, `sops`, `dup_refs`, `unsent`, `statute`, `czar_triggers`, `hel` |

Configuration keys read by the probes (`probes::Cfg::load`): `COCKPIT_TRACE_LINES`,
`SPIRA_MAX_LIVE_DWARVES`, `SPIRA_SCOPE_LABEL`, `SPIRA_CZAR_LABEL`, `SPIRA_WIKI`, `SPIRA_MAIL`,
`SPIRA_QUEUE_BATCH_MAX`, `SPIRA_QUEUE_BATCH_WAIT`, `SPIRA_BATCHED_STRANDED_GRACE_SECS`,
`SPIRA_CERT_WINDOW_MINS`, `SPIRA_PROD`, `SPIRA_CI_LABEL`, `SPIRA_QUEUE_WAIT_LABEL`, `SPIRA_CI_PARK_MAX`,
`SPIRA_CTRL`, `SPIRA_REPO_MAP`, `SPIRA_ROUND_CERTIFY_WALL_SECS`, plus `SPIRA_RUN` and the instance name.
Whether a scheduler writes at all is `SPIRA_RUNTIME_COCKPIT_TIER_WRITE`, read by the scheduler.

Environment-only settings: `SPIRA_COCKPIT_HISTORY_MAX` (rows kept, default 20160),
`SPIRA_COCKPIT_WINDOW_HOURS` (default 24), `SPIRA_CAPACITY_PAUSE` (path of the capacity pause file), and the
test seam `SPIRA_BDJSON_FIXTURE` (read bead content from a simulation instead of the store).

## State it owns

| Path | Format |
|---|---|
| `<run>/cockpit.tiers/<tier>.env` | One tier's raw `KEY=value` lines, replaced only when changed |
| `<run>/cockpit.env` | The merged snapshot: every tier's keys, single-quoted, plus `SP_WRITER` and `SP_COLLECTOR_REV` |
| `<run>/cockpit-history.csv` | One row per change of the token and rate-limit figures: `ts,tok_win,tok_dwarf_win,tok_sess_win,tok_dwarf_turns,tok_sess_turns,ratelim_5h,ratelim_7d` |
| `<run>/cockpit-history.csv.<epoch>` | A history file rotated aside when its column set changed |
| `<run>/.cockpit-history.lock` | The lock every history writer holds |
| The `slots` time-series rows under `<run>` | `live`, `ceiling`, `ready`, `capacity_paused`, appended only when a field changed |

The code that writes these lives here; the process that runs it is the scheduler.

## How it works

A probe is a function from configuration to a key list. Probes do not quote their values; the publish step
is the only place that quotes. A probe that cannot read its source emits `?` for the affected key, never
`0`, so a failed read cannot be mistaken for an empty result.

`tiers::observe` runs each probe on that probe's own long-lived worker thread, started on first use, so the
number of threads is bounded by the number of probe names. Each probe is awaited for its own timeout,
measured from the start of the observe call. The answer for each probe is a `Fragment` with one of four
statuses:

| Status | Meaning | Keys carried |
|---|---|---|
| `ok` | The probe answered in time | Its fresh keys |
| `stale` | It failed or overran, and an earlier good answer exists | The last good keys, with the time they were read |
| `error` | It failed and has never answered | Only the keys `probes::unread_keys` names for it, as `?` |
| `timeout` | It overran, or its previous run is still going, and it has never answered | The same |

A probe still running from a previous observe is not started again; it is answered as a fault. A panic in a
probe is caught on its worker. The CPU time, read calls and program starts a probe incurs are charged to
the task that asked, including work a late probe finishes after the observe returned.

`tiers::publish` writes the tier's file, then merges every `*.env` file in `cockpit.tiers` in name order,
the first occurrence of a key winning, into `cockpit.env`. Each file is replaced only when its content
differs. After writing, it sets the in-flight segment (`SP_INFLIGHT_SEG`) on every status-line file under the
status root through `ctx_meter::status::set_inflight`; a file that already shows the segment is only
touched, which is what tells the status line its writer is alive. If any history column changed, it appends
one history row under an exclusive file lock. The history file is trimmed back to the configured maximum
once it exceeds it by ten percent, and is rotated aside rather than overwritten if its header no longer
matches.

A key that carries an age holds the epoch second the age counts from, and the reader turns it into an age
at its own clock (`cockpit_ops::health::ages`). That is what lets an idle snapshot go unwritten, and it
means the file's modification time and `SP_AT` say nothing about whether the collector is alive. A reader
judges that from when the `cockpit-tier-5s` task last fired, as `scheduler status` reports it; `world
cockpit-age` prints that figure, and no reply reads as stale. The header's loop-task ages (`SP_SENTINEL_AGE`,
`SP_OPS_AGE`, `SP_HEIMDALL_AGE`) come from the same reply and are never stored.

The `round` probe reads the store's batch list and the bead rows of the pool, and no log. It always emits
`SP_ROUND_POOL` (unheld beads waiting for a round) and `SP_ROUND_CAP` (`SPIRA_ROUND_CERTIFY_WALL_SECS`), and
`SP_ROUND_STATE` as `open`, `idle` or `?` when the batch list could not be read. While any batch is live it
emits `SP_ROUNDS_N` and, for at most four of them, `SP_ROUNDS<i>_NAME`, `_PHASE`, `_OPENED`, `_N`,
`_MEMBER<j>` (up to twelve, each `id|state`), `_EJECT_N`, `_EJECT<j>` and `_PROGRESS`, the time of the last
progress the store or the forge showed. For a round with a pull request it adds `_PR`, `_PRSTATE`, `_CI`,
`_CI_STEP`, `_CI_START` and `_WALL` from the `forge.<field>` lines of the queue's record for the open batch,
so the probe itself never asks the forge. `_STALL` is set when the round has no members, or when its pull
request is closed or merged while the batch is still live. With no live batch it emits the last round's
name, verdict and time. The first stop in force on the `rounds` lane is carried as `SP_ROUND_STOP` with its
owner, reason and release condition.

The serial pass (`probes::full_pass`) runs the probes in a fixed order, emitting `SP_AT` (the pass's start
time) first and `SP_PASS_SECS` last, so the snapshot's age bounds its oldest reading.

Bead content is read through the store's content verbs over its socket. Reads shared between probes go
through `io::shared_read`, a file-backed memo with a time-to-live and a lock, so several callers asking for
the same listing make one fetch. The command-line program resolves the harness configuration into its own
environment at startup (`io::bootstrap_config`), never overwriting a variable already set.

## How it fails

| Trigger | Result | What clears it |
|---|---|---|
| The run directory does not resolve | The configuration error, exit 1 | `SPIRA_RUN` resolving |
| `once` or `probe`: the probe configuration does not load | `cockpit-collect: <configuration error>`, exit 1 | The named key resolving |
| Unknown verb | `cockpit-collect: unknown subcommand '<x>'`, then `usage: cockpit-collect [once\|history\|sweep-temps\|probe <name>\|check-config]` and a second line saying no arguments means `once`; exit 1 | A listed verb |
| `probe` with no name | The same usage, exit 1 | A probe name |
| `probe` with a name no probe answers to | `usage: cockpit-collect probe [now\|core\|core_detail\|unsent\|strands\|sops\|ratelim\|reachable\|well\|repo_labels\|livelock\|dup_refs\|statute\|drift\|mail\|czar_triggers\|hel\|goodput\|queue\|slots\|admission\|tsd]`, exit 1 | A probe name |
| `metrics` with fewer than two paths | `usage: cockpit-collect metrics <reap.log> <dwarf-ledger.log> [hours]`, exit 1 | Both paths |
| `metrics` with hours that is not a number | `cockpit-collect metrics: bad hours: <error>`, exit 1 | A number |
| In the scheduler: `Cfg::pinned` cannot load | The error is returned to the caller and nothing is pinned | The next call loads again; a loaded configuration is kept for the life of the process |
| In a tier: a probe fails, panics or overruns its timeout | Its fragment is `stale` (last good keys), or `error` / `timeout` (its unread keys as `?`); other probes are unaffected | The probe's next run that answers in time |
| In a tier: a probe is still running from an earlier observe | It is not started again and is answered as a fault | The earlier run finishing |
| `publish` given an empty tier name or one containing `/` | `not a tier name: "<x>"` returned to the caller; nothing is written | A valid tier name |
| The history lock cannot be taken | `cockpit-collect: history row skipped, cannot lock <run>/.cockpit-history.lock: <error>` on standard error; the snapshot is still written | The next publish with a changed history column |
| `sweep-temps` found leftovers | `cockpit-collect: swept <n> stale temp(s) from <run>` on standard error; exit 0 | Not a failure |

## How it is tested

Unit tests are inline in each module. Probes are tested over literal inputs and injected clocks, the
store is replaced by a scripted transport (`store::scripted`), and the tiers are driven with a stand-in
probe function (`tiers::observe_with`) to exercise timeouts, stale answers and the skip of a still-running
probe. Two integration targets run under the `integration` feature: `pinned_config` shows that a refused
configuration is not pinned and a resolved one survives the file's removal, and `no_fork_edges` scans the
sources for any start of another harness program not marked `FORK-EDGE:`, with a planted positive control,
and separately forbids the `now` probe from starting two named children. The scheduler's own tests cover the
tier tasks. Not covered here: the probes against a live store.

See the group document: [Cockpit](../docs/components/cockpit.md).
