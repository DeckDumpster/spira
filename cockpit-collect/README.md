# cockpit-collect

`cockpit-collect` is the collector behind the operator's surfaces. It is a library of probes, each of which
reads one aspect of the system (live dwarves, the work in flight, slots, rate limits, the landing funnel) and
returns a list of `KEY=value` pairs, plus the tier machinery that runs groups of probes under timeouts and
merges their answers into one snapshot, published retained on `cockpit/snapshot`. The scheduler (`spira-runtime`) links the
library and calls it from three tier tasks; nothing else publishes the snapshot. A small command-line program
over the same library runs a probe by hand. It reads through `spira-store`, `store-view`,
`dwarf`, `tsd`, `strand` and `runtime`, and publishes through `spira-pub`.

## Interface

Program `cockpit-collect`:

| Verb | Effect |
|---|---|
| `probe <name>` | Run one probe and print its keys |
| `snapshot` | Print the snapshot retained on `cockpit/snapshot`; exit 1, saying why, when there is none to read |
| `check-config` | Verify that the configuration this program needs resolves |

Probe names accepted by `probe` and by the tiers: `now`, `slots`, `inflight`, `core_detail`, `unsent`, `well`,
`repo_labels`, `strands`, `ratelim`, `goodput`, `dup_refs`, `czar_triggers`, `hel`.

A key is computed only when a reader uses it: the ops pane (`lc-view tui`), a Loom page, the watchtower
sweep, or a program that parses the snapshot (`cockpit-collect snapshot` prints it). A probe or key none of them reads is removed
with its tier row and its tests, not kept for a reader that may come.

Library entry points:

| Function | Caller | Purpose |
|---|---|---|
| `tiers::observe(probes)` | The scheduler's tier tasks | Run the named probes concurrently, each within its own timeout; return one `Fragment` per probe |
| `tiers::publish(run, tier, kv, send)` | The tier tasks' publish effect | Write the tier's keys, re-merge every tier and send the snapshot |
| `tiers::published`, `tiers::slots_sample` | The tier tasks | Presence check and the `slots` time-series row |
| `probes::run(name, cfg)`, `probes::render` | The tiers and the CLI | One probe, and `KEY=value` rendering |
| `probes::Cfg::pinned()` | Long-lived callers | The probe configuration, loaded once per process |
| `probes::set_units` | The scheduler | Hand the probes a unit manager so they ask it instead of starting a program |

The cockpit snapshot program's three tiers and their probes (cadence is in each tier's name):

| Tier | Probes |
|---|---|
| `5s` | `now`, `slots`, and the ops document's fast group |
| `60s` | `inflight`, `well`, `repo_labels`, `strands`, `ratelim`, `goodput`, and the ops document's slow group |
| `600s` | `core_detail`, `dup_refs`, `unsent`, `czar_triggers`, `hel` |

Configuration keys read by the probes (`probes::Cfg::load`): `COCKPIT_TRACE_LINES`,
`SPIRA_MAX_LIVE_DWARVES`, `SPIRA_SCOPE_LABEL`, `SPIRA_CZAR_LABEL`, `SPIRA_QUEUE_BATCH_WAIT`,
`SPIRA_BATCHED_STRANDED_GRACE_SECS`, `SPIRA_CERT_WINDOW_MINS`, `SPIRA_CI_PARK_MAX` and `SPIRA_REPO_MAP`,
plus `SPIRA_RUN`. `unsent` and `dup_refs` also push to `SPIRA_METRICS_ENDPOINT` the gauges the
branch-backlog alert rules read: `spira_unsent_oldest_at{repo}` and `spira_closed_stranded_oldest_at`
(epoch times, the probe's own when there is none), `spira_batched_stranded`,
`spira_unadopted_refs`, `spira_orphan_work` and `spira_duplicate_refs`. A reading that could not be
taken is not pushed, and a pass that left something unread pushes a count or time only if it found one. The probes push only when they run, so the rules judge the latest reading however
old; `repo="-"` and `state="none"` mark a reading that found nothing to age.
Whether a scheduler writes at all is `SPIRA_RUNTIME_COCKPIT_TIER_WRITE`, read by the scheduler.

Environment-only settings: `SPIRA_CAPACITY_PAUSE` (path of the capacity pause file), and the
test seam `SPIRA_BDJSON_FIXTURE` (read bead content from a simulation instead of the store).

## State it owns

| Path | Format |
|---|---|
| `<run>/cockpit.tiers/<tier>.env` | One tier's raw `KEY=value` lines, replaced only when changed |
| `cockpit/snapshot` (retained topic) | The merged snapshot as one JSON string: every tier's keys, single-quoted, plus `SP_WRITER` and `SP_COLLECTOR_REV` |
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
| `error` | It failed and has never answered | None |
| `timeout` | It overran, or its previous run is still going, and it has never answered | None |

A probe still running from a previous observe is not started again; it is answered as a fault. A panic in a
probe is caught on its worker. The CPU time, read calls and program starts a probe incurs are charged to
the task that asked, including work a late probe finishes after the observe returned.

`tiers::publish` writes the tier's file, then merges every `*.env` file in `cockpit.tiers` in name order,
the first occurrence of a key winning, into the snapshot. The tier file is replaced, and the snapshot sent,
only when its content differs; a process's first publish always sends.

A key that carries an age holds the epoch second the age counts from, and the reader turns it into an age
at its own clock (`cockpit_ops::health::ages`). That is what lets an idle snapshot go unwritten, and it
means the tier files' modification times and `SP_AT` say nothing about whether the collector is alive. A reader
judges that from the pulse `cockpit-snapshot` keeps under the run directory (`scheduler_link::cockpit_writer_status`); `world
cockpit-age` prints that figure, and no pulse reads as stale. The header's loop-task age (`SP_SENTINEL_AGE`)
comes from the scheduler's `scheduler tasks` reply and is never stored.

Bead content is read through the store's content verbs over its socket. Reads shared between probes go
through `io::shared_read`, a file-backed memo with a time-to-live and a lock, so several callers asking for
the same listing make one fetch. The command-line program resolves the harness configuration into its own
environment at startup (`io::bootstrap_config`), never overwriting a variable already set.

## How it fails

| Trigger | Result | What clears it |
|---|---|---|
| The run directory does not resolve | The configuration error, exit 1 | `SPIRA_RUN` resolving |
| `probe`: the probe configuration does not load | `cockpit-collect: <configuration error>`, exit 1 | The named key resolving |
| No verb, or an unknown one | For an unknown verb `cockpit-collect: unknown subcommand '<x>'`; then `usage: cockpit-collect <probe <name>\|snapshot\|check-config>`; exit 1 | A listed verb |
| `probe` with no name | The same usage, exit 1 | A probe name |
| `probe` with a name no probe answers to | `usage: cockpit-collect probe [now\|slots\|inflight\|core_detail\|unsent\|well\|repo_labels\|strands\|ratelim\|goodput\|dup_refs\|czar_triggers\|hel]`, exit 1 | A probe name |
| In the scheduler: `Cfg::pinned` cannot load | The error is returned to the caller and nothing is pinned | The next call loads again; a loaded configuration is kept for the life of the process |
| In a tier: a probe fails, panics or overruns its timeout | Its fragment is `stale` (last good keys), or `error` / `timeout` (no keys); other probes are unaffected | The probe's next run that answers in time |
| In a tier: a probe is still running from an earlier observe | It is not started again and is answered as a fault | The earlier run finishing |
| `publish` given an empty tier name or one containing `/` | `not a tier name: "<x>"` returned to the caller; nothing is written | A valid tier name |

## How it is tested

Unit tests are inline in each module. Probes are tested over literal inputs and injected clocks, the
store is replaced by a scripted transport (`store::scripted`), and the tiers are driven with a stand-in
probe function (`tiers::observe_with`) to exercise timeouts, stale answers and the skip of a still-running
probe. One integration target runs under the `integration` feature: `no_fork_edges` scans the
sources for any start of another harness program not marked `FORK-EDGE:`, with a planted positive control,
and separately forbids the `now` probe from starting two named children. The scheduler's own tests cover the
tier tasks. Not covered here: the probes against a live store.

See the group document: [Cockpit](../docs/components/cockpit.md).
