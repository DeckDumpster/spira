# spira-runtime

`spira-runtime` is the one long-running process that hosts the harness's loop, and is called the scheduler.
Every periodic job of the harness, called a task, is a handler registered in this process: claiming beads,
running gates, cutting rounds, landing, sweeping, watching for trouble. The crate supplies what the contract
crate [`runtime`](../runtime/README.md) leaves abstract: the settings read once at start, the table of tasks,
the runners that perform their effects, the sources that turn outside happenings into events, the sink that
records what the loop did, and a control socket. The unit manager starts it; the lifecycle store is its
journal; [`spira-world`](../spira-world/README.md) halts and resumes it; the
[`watchdog`](../watchdog/README.md) restarts it when it stops turning. The tasks, each a decider under `deciders/`, are
catalogued in [runtime tasks](../docs/components/runtime-tasks.md); this document covers the host around
them and the engine checks in `runtime-watchers`.

## Interface

### Program

| Verb | Purpose | Exit |
|---|---|---|
| `serve` | run the loop until stopped | 1 on a start-up refusal |
| `check-config` | resolve every key the service would read and print one `name=mode` line per task, then `ok <config hash>` | 1 with the key named |
| `reflect <ids>…` | run one task's inference step, as the child that task starts | 1 on error |

Any other command line prints the usage and exits 2.

### Unit

`systemd/spira-runtime.service` is a notify-type unit with a 30 second watchdog. It restarts always, 5
seconds apart, at most five times in 300 seconds, is ordered after the lifecycle store's service, and
appends its output to `<run>/spira-runtime.log`. It declares `Plane=observability`.

### Control socket

The socket at `SPIRA_RUNTIME_SOCKET` is served from its own thread. A request is one JSON list of words; the
reply is a head line with an exit code and a body length, then the body.

| Request | Reply |
|---|---|
| `scheduler status` | the status document as JSON, with a `repin` section |
| `scheduler halt [reason…]` | submits `scheduler.halted` on the stream `scheduler.halt`; replies `scheduler.halted <event id>` |
| `scheduler resume` | submits `scheduler.resumed`; replies `scheduler.resumed <event id>` |
| `scheduler repin <key>` | `{"state","held","wanted"}`; state is `unchanged`, `pending`, or `restart` for a key no task pins |
| `scheduler running <key>` | the value the loop holds for a key that tasks pin |
| `scheduler bound` | JSON: each bound the dwarf-calling task enforced on its last pass |
| `scheduler holds` | JSON: the overload holds still standing after its last pass (id, placed_by, placed_at_ms, bead) |
| `scheduler uncalled` | JSON: the beads that task last declined to call a dwarf for |
| `scheduler fleet` | JSON: the live dwarves the last pass counted, split into pool, directed, lane, other and unrecorded, each with its count and beads, and the pass time |
| `scheduler state <task>` | the task's carried state body as stored; refused with `<task> carries no state yet` or `no task <task>` |
| anything else | refused: `unknown request … (scheduler status|halt [reason]|resume|repin <key>|running <key>|bound|holds|uncalled|fleet|state <task>)` |

A halt or resume reply means the event was queued, not that a turn has applied it; `status` shows `halted`
once it has.

The status document has `schema` (1), `at`, `passed_at` (the time of the last turn that committed),
`halted`, `held` (effects held by the halt), `tasks` and `classes`. Each task entry has `name`, `mode`,
`plane`, `effects`, `state`, `last_fired_at`, `last_due_at`, `lag_ms`, `next_due_at`, `observed_at`,
`last_outcome`, `last_commands` and `in_flight`. Each class entry has `class`, `depth` and `refusals`. The
`repin` section has `pending` (key to held and wanted value) and `waits` (what a pending key waits for).

### Config keys

The service's own keys follow. Each task row and each source adds its own; `check-config` checks the union.

| Key | Use |
|---|---|
| `SPIRA_LC_SOCKET` | the lifecycle store's socket: journal, store reads, change feed |
| `SPIRA_RUNTIME_SOCKET` | where the control socket is bound |
| `SPIRA_RUN` | the run directory |
| `SPIRA_UNITS` | unit backend: `systemd`, `process`, `scripted` or `cli` |
| `SPIRA_TASK_MODE_OVERRIDES` | `name=observe` or `name=act` for each task to run in other than its declared mode, separated by commas or spaces; empty by default |
| `SPIRA_RUNTIME_STALL_LIMIT` | stalls of one handler call before its stream is quarantined |
| `SPIRA_RUNTIME_SWEEP_SECS` | sweep interval; also the cadence of several watchers |
| `SPIRA_RUNTIME_HEARTBEAT_URL`, `SPIRA_RUNTIME_HEARTBEAT_SECS` | the heartbeat check |
| `SPIRA_POOL_CAP_STORE`, `_UNIT`, `_GIT`, `_FORGE`, `_HOST`, `_CONTAINER`; `SPIRA_RUNTIME_BROKER_CAP` | effect class caps |
| `SPIRA_VICTORIALOGS_URL`, `SPIRA_METRICS_ENDPOINT` | where journal history and metrics are shipped |
| `SPIRA_HOME_REPO`, `SPIRA_REPO_MAP`, `SPIRA_QUEUE_DIR` | repositories and queues |
| `SPIRA_MAIL`, `SPIRA_MAIL_READERS`, `SPIRA_WIKI`, `SPIRA_ASK_LABEL`, `SPIRA_SCOPE_LABEL` | mailboxes, wiki, labels |
| `SPIRA_GH`, `SPIRA_GH_API`, `SPIRA_BROKER_GH_TOKEN`, `SPIRA_BROKER_GH_CONFIG_DIR` | forge access |
| `SPIRA_SUBMISSION_ADDR`, `_PORT`, `_CERT`, `_KEY`, `_PASSWORD_FILE`, `_USER`, `_FROM`, `_RCPT_DOMAIN` | the SMTP submission listener, which runs in the `source-submission` program, not in this process |
| `SPIRA_MARGIN_URL`, `SPIRA_MARGIN_TOKEN_FILE` | the review reader's change feed |
| `SPIRA_RUNTIME_LOG_DEBUG` | the wide event log |

From the environment it needs `XDG_RUNTIME_DIR`, and under the unit manager `NOTIFY_SOCKET` and
`WATCHDOG_USEC`.

### Topics published

Publishers are built at first use, one per client name. Conditions and states are retained; reports are not.

| Topic | Client | Payload |
|---|---|---|
| `watch/<row>/<subject>` | `spira-runtime` | a condition: `level`, `text`, `since`, `at` |
| `watch/<row>/event` | `spira-runtime` | a one-time report |
| `mail/<mailbox>/<id>` | `spira-runtime` | unread mail |
| `pr/<repo>/<n>` | `queue.step` (batch pull requests), `publish` (publish pull requests) | the state of a pull request, with failing checks in `fail` |
| `issue/<repo>/<n>` | `intake.gh` | an issue seen by intake |
| `alarm/<key>` | `heimdall` | an alarm |
| `review/<id>` | `margin-comments` | a reader comment, or the end of a pass on a design page |

### Metrics

`spira_runtime_children_started`, `spira_runtime_effect_cpu_seconds`, `spira_runtime_effect_read_calls`,
`spira_runtime_sweep_found_total`, `spira_runtime_offload_spilled_total`, and for the forge
`spira_gh_api_calls` (by caller and outcome `fresh`, `cached`, `refused`, `failed`), `spira_gh_api_remaining`
and `spira_gh_api_limit`.

## State it owns

**Files.**

| Path | Written by | Content |
|---|---|---|
| the control socket | `spawn_control` | replaced if a previous process left one |
| `<run>/spira-runtime.log` | the unit | the process's output; each service line carries a UTC stamp |
| wide event log under `<run>` | `OtlpSink` | one log record per wide event, read by the metrics collector |
| `<runtime dir>/spira-runtime-inflight.json` | the engine | the handler call under way |
| `<run>/margin/through` | margin source | the sequence a restart resumes the change feed from |
| `<run>/margin/done/<seq>` | margin source | marks for changes already delivered |
| `<run>/reconciler.log` | reconciler runners | one line per recorded verdict or remedy |
| `<run>/landing.log` | reconciler remedy | a line for a stranded-run remedy |

At start it removes `<run>/task-ticked` if it exists.

**Store rows**, all through the lifecycle store's socket:

| Rows | Writer |
|---|---|
| each task's saved state, open effects, schedule rows, poison rows | the engine, as task `scheduler` |
| the halt flag and the held effects (keys `halted`, `held`) | the engine |
| the effect ledger (`journal done <id>`) | `Effects::once`, for reconciler remedies and mail |
| `reconciler-status` rows | the flow pass |
| events on `scheduler.config` (`config.repin.wanted`, `config.repinned`) | the control socket and `Repin` |

**Topics.** It is the only publisher of the topics listed above, and holds in memory what it has published
so it can publish it again.

## How it works

### Start

`serve` runs these steps in order and exits 1 if one fails.

1. `check_config` resolves every declared key.
2. `Settings::load` reads them once into one value. Settings are pinned: no task reads configuration
   afterwards, and a read of an undeclared key is refused. `Settings::hash` is stamped on every wide event
   as `config.hash`, beside `runtime.version`.
3. The in-flight marker is opened. A marker left by the previous process is counted as a stall.
4. The notifier is built. The loop's longest sleep is a third of the watchdog period, and a kick is sent
   from the loop thread at most once per half of that.
5. The sink and the journal client are built. Journal history is shipped to the log store by a separate
   thread and never read back.
6. The engine is opened on a worker thread under a 100 second deadline, inside the unit's 120 second
   `TimeoutStartSec`; systemd arms the watchdog only once `READY=1` is sent, so it never cuts a start. The
   journal is waited for up to 60 seconds, the longest an activation waits for a restarted store's first
   answer. Each read keeps its 5 second deadline; a read that fails sooner waits out the rest of its 5 seconds
   for the store to say it is serving (a `serve/spira-lc` publication not yet heard), and is asked again
   as soon as it does.
7. If `<run>/world.halted` exists, the engine is halted before its first effect.
8. The store views are installed and loaded, and the sweep is armed.
9. Each task is declared to the engine, which runs none of them. A task runs when a cause of its own delivers:
   a retained topic, its files (delivered once at start), the store views loaded at start, a unit's end, its
   period falling due, or a deadline the journal restored.
10. The unit backend is built once and shared by the unit effects and the `unit.ran` source.
11. Sources start, the control socket is bound, `READY=1` is sent, and the host loop runs.

### Holding its code in memory

Before it reports ready, the scheduler raises its soft `RLIMIT_MEMLOCK` to the hard one and locks its code with `mlock2(MLOCK_ONFAULT)`: the program's executable mappings, its read-only mappings, then the loaded shared libraries' executable and read-only mappings, each in address order, until the limit. A page already resident is held at once, any other when first used; no page is read ahead. Its start wide event carries `code.bytes`, `code.held_bytes` (`VmLck` after the step), `code.held_through` and, when short, `code.held_short_by` (`RLIMIT_MEMLOCK hard=<bytes>`); a failed call is `code.hold_error`. A shortfall never stops the start.

Under the host's limit the first `code.held_bytes` of code, in that order, is held. Without a higher limit the rest is not guaranteed: it can still be evicted and read back from disk. The setting is `LimitMEMLOCK` of the user manager (`user@.service`); no unit here sets it.

### The task table

Each decider's row is composed by the build from its directory. The host machinery (settings loading, registration and waking, the engine's start-up, the control socket and status, re-pinning, the sink, the store projection and the sources) is [`runtime-host`](../runtime-host/src/lib.rs), which reads no row; this crate is `main` and the binding of the service's effects to it.

| Field | Meaning |
|---|---|
| `name` | the task's name; its stream is derived from it |
| `reads` | the store key prefixes it decides from |
| `plane`, `signal` | its plane, and the effects it may run through a halt |
| `boot`, `cadence_ms` | the tick a cause wakes it with, and the least time between two |
| `effects`, `runners` | the effects it may request, and the function that performs each |
| `keys` | the config keys it pins |
| `build` | makes its `Registration` from the settings |

`DeciderRows`, generated by `build.rs` from the `task.toml` files under `deciders/`, is the row of each decider, composed from its declaration alone (its wakes, reads, effects, config keys, cadence, files and source program) and the `Decide` type its directory exports. A `task.toml` that names a `group`, or lies outside `deciders/`, stops the build naming the file.
`registrations()` builds every row in its declared mode, or the one `SPIRA_TASK_MODE_OVERRIDES` gives it. `routes()` maps every effect name to
its runner, taking shared effects (`watch.publish` and the `unit.*` effects) from `SHARED`.
The generated `DECIDER_CLASSES` and `SHARED_CLASSES` give every effect its class. `watch.publish` is a signal effect for every task.

A row declares what it decides from, and that decides when it runs. `registrations()` gives every row a
`runtime::Wake`: its `Reads` prefixes, its `files` (files and directories, resolved from settings), its
cadence as the minimum gap between ticks, and its `period` when its duty is a period. A row runs on a
change to a listed prefix (`store.changed`), on a change to a declared file or to a file directly in a
declared directory (`file.changed`), on a message on a topic one of its `topics` filters selects
(`topic.changed`; the run carries the message in `Ctx::delivered`), at a due time it reports itself, on its period if it has one, or when the
sweep finds the store moved under a prefix with no wake having named it. A row with no period runs no tick
because time passed. `Undeclarable` differs from `None` only in carrying the reason the row's store reads
cannot be stated as prefixes; a test refuses an empty reason.

A subscription's delivery (`Delivery::AtOnce`, `Batch { window_ms }` or `OnDemand`, set per declared cause with `Wake::by_cause`) says how what it heard reaches the
task: a burst is one run carrying every file heard (`Ctx::delivered`), never one run each. It belongs to
the subscription the scheduler holds; neither the source nor the task changes when it does. An `OnDemand`
cause arms no run, is never swept and is not armed by a reload: what it heard is held, up to `WINDOW` paths
(past that, the task's on-demand files), and the task's next run for any other cause carries it.

### Sources

Each source is a future on the loop's runtime and owns no thread; blocking work goes to the worker pool.
All are refused under virtual time, where scripted sources stand in.

| Source | Listens to | Submits |
|---|---|---|
| `mail.arrived` | `new/` and `cur/` of each mailbox in `SPIRA_MAIL_READERS` (inotify on Linux, a listing every 250 ms elsewhere) | `mail.arrived` with the mailbox and whether a machine event mail is among the unread; once at start per mailbox holding unread mail |
| `unit.ran` | the unit backend's completions, drained every 500 ms | `unit.ran` on the stream of the task whose name the unit carries, else on `units`; rows that declare a unit hear `unit/<name>/ran` instead |
| `store.changed` | the store's `watch` request, held open on the store socket | memory-only `store.changed` with the revision and the keys that changed, or a reload flag |
| `file.changed` | inotify on every file and directory a row declares | `file.changed` with the paths that changed; every declared path once at start |
| `topic.changed` | the broker, subscribed to every filter a row declares; dormant while none does | memory-only `topic.changed` per message, what is retained again at each subscribe; `topic.feed` when the subscription is made or lost |
| `margin.changed` | a 30 second long-poll of the reader's change feed | memory-only `margin.changed` per answer with changes; `margin.unreachable` once when it starts failing |

The store source applies each answer to the in-process views
before sending its event, and sends the next watch only then, so a full queue holds the watch back. The
margin source retries from 1 second, doubling to 30. The margin source is dormant without a URL, and the context source unless
`SPIRA_RUNTIME_COCKPIT_TIER_WRITE` is true.

The SMTP submission listener is the `source-submission` program, hosted like the other source programs
and resident: one instance is started with the scheduler and again, after 1 second doubling to 30, when
it ends. It writes `submission.accepted` and `submission.refused` on its socket unasked; the host submits
them on the same channel as every source's and tells the program whether `submission.accepted` was
journaled, so the client hears `250` only then and `451` otherwise. `submission-provision`'s reload is a
message to it. A failure of the program, or an address it refuses, stops nothing else.

### Watchers

`wake-audit` and `topic-feed` below are engine checks of `runtime-watchers`, run by the engine and reported under `checks`. A watcher's handler is pure. On its tick it requests an
observe effect; the runner takes a snapshot (a hosted program reads files under `<run>`, the store socket, git and the forge); the handler decides
from the snapshot and its saved state and requests `watch.publish`.

| Watcher | Runs on | Condition or action | Topic |
|---|---|---|---|
| `deploy.verdict` | `forge.changed` push and check; the give-up time it armed | a deploy verdict per merge; a note to the operator on a failed deploy; the home repository's red daily acceptance run | `watch/deploy-verdict/<repo>` from a failed deploy or a red acceptance run until a later success |
| `cr-cadence` | cadence | keeps one scheduled code review open; a review gone stale; opening the next failed | `watch/cr-cadence/cr-<n>`, `/all`, `/event` |
| `margin-comments` | `margin.changed` | each reader comment is published on `review/<id>`; a publish unseals a code review, or is said on a design page's `review/<id>` | `watch/margin-comments/all` while the feed is unreachable past 3 minutes; `/event` for an act dropped after 20 tries |
| `asks` | `planning/`, `lifecycle/`, cadence | an open question the store already settles | `watch/asks/<ask>-<hash>` |
| `design-asks` | same | a design document in draft or review that no open question names | `watch/design-asks/all` |
| `brain-dirty` | cadence | a wiki path uncommitted past `SPIRA_BRAIN_DIRTY_AGE` | `watch/brain-dirty/all` |
| `writer-grants` | `serve/spira-lc`, activation lock, `serve/writer-grants` | the store's content writer lacks a grant, or grants are unreadable with no activation under way | `watch/writer-grants/all` |
| `wake-audit` | cadence | folds the engine's missed wake-ups: one report per cause | `watch/wake-audit/event` |
| `duties` | `lifecycle/`, `duties/`, `batches/`, `asks/` | marks a WAITING duty DUE when the row its condition waits on says so, and any open duty overdue at its deadline | `duty/<owner>/<id>` |
| `supersede-duty` | `lifecycle/`, `readiness/` | adjudicates each supersede request: supersedes the bead when its successor landed, else lifts the hold | `watch/supersede-duty/<id>` |
| `skuld-drafts` | `lifecycle/`, `planning/` | holds a DONE Skuld request with unfiled drafts until each is filed or declined, saying when drafts await a steward or are past its deadline; once the source check has no objection it files the drafts and applies the replacements (`work skuld-file`, `work skuld-amend`), and on `gaps` before a chain's third round files the redraft and declines the drafts (`work skuld-redraft`, `work skuld-decline`) | `watch/skuld-drafts/<request>`, `watch/skuld-drafts/event` |
| `forge-hook` | `funnel.state` | holds `watch/forge-hook/funnel` while Funnel is not forwarding `/github` to the listener, and gives `forge.changed` its Funnel-returned cause | `watch/forge-hook/funnel` |
| `topic-feed` | `topic.feed` | holds `watch/topic-feed/broker` while the runtime is not subscribed to the broker | `watch/topic-feed/broker` |
| `claim-count` | `lifecycle/`, `readiness/` | a live bead at or past its fourth builder claim | `watch/claim-count/<id>` |
| `steward-overruled` | `facts/`, and the time the oldest return leaves the window | a product whose steward returns of the last 30 days, at least 10 of them, are overruled more than one time in ten | `watch/steward-overruled/<product>` |
| `steward-upkeep` | `lifecycle/` | checks a product's brief against the landing ref after an item lands, and asks the operator for each amendment | none |
| `bead-sweep` | `lifecycle/`, `readiness/`, `planning/`, cadence | classifies every live bead (OK, BLOCKED, HELD, ASK, SUSPECT); repairs an open bead with no lifecycle row | `watch/bead-sweep/<id>` |
| `overrides` | boot, end of a landing, cadence | runs `overrides.sh apply`; the cadence pass is a probe | `watch/overrides/all` while the pass fails |
| `readiness-dependents` | `lifecycle/` | has the dependents of each changed record judged again | none |
| `hold-sweep` | `lifecycle/`, `readiness/`, `planning/`, branch refs, verdict files | lifts, nudges and files for held beads | none; store rows |
| `flow.watch` | `lifecycle/`, `planning/`, its files, its own deadlines | the flow pass: backlog trend, velocity, dwell, round health; one mail per confirmed gap | none; mail and `reconciler-status` rows |

A condition keeps its `since` while it holds and its text while the line is unchanged. A row's conditions
are bounded to 16 KiB; lines are cut at 1 KiB and those past the bound are counted as "and N more". A
publish input is split into parts of at most 16 KiB.

### Publishing

`WatchTopics` performs `watch.publish`. It records a clear before sending anything, publishes values, then
sends clears and waits up to 5 seconds for the broker to take them; a clear not taken is kept and sent
again. On reconnect it republishes everything it holds and resends owed clears. An observe's input carries
what the row last published, and whatever of that this process has never said is published, so a restarted
process says it again. A broker that cannot be reached is not an effect failure.

### Heartbeat

The engine check `heartbeat` (reported under `checks` in `scheduler status`, never among its tasks) runs every `SPIRA_RUNTIME_HEARTBEAT_SECS`. It requests the probe `heartbeat.ping`, an
HTTP GET with a deadline of half a beat clamped to 0.5 to 10 seconds, only when another task's events have
advanced since the last beat. Its timer is memory-only.

### Re-pin

`scheduler repin <key>` reads the key from the files again. For a key tasks pin, a changed value is recorded
as wanted and a `config.repin.wanted` event is submitted. `Repin::apply` runs at the start of a turn. It
leaves a key waiting while the local batcher is driving a round and pins that key, or while a task that pins
it has an effect in flight. Otherwise it builds new settings, rebinds the handlers of every task that pins
the key, wakes them, and journals `config.repinned`. A key told again with an unchanged value only wakes the
tasks that pin it.

### Hosts

`worker-host`'s `hold_sweep.rs` gives the reconciler its reads: unit states from one bus snapshot per pass,
disk use, the store, the forge. `Effects::once` asks the store `journal has-done <id>` before a remedy or a
mail and records `journal done <id>` after. `runtime-host`'s `broker_host.rs` runs brokered work as `timeout -k 5 <bound>
spira-lc work-exec <id>`. `forge.rs` makes one REST call per question with ETag validation. Every read goes
through `conditional_get`, which first asks `api_budget::exhausted_until`: when the last answer's rate
headers said no calls remain and the reset time they named has not passed, it sends nothing and fails the
read, counted as `refused`. The budget is whatever the forge last reported, so before any answer has been
seen nothing is refused.

### Wide events

One record is written per unit of work, and `OtlpSink` writes it as a log record whose body is the unit
name. Records come from two writers. The engine writes `dispatch`, `effect`, `effect.refused` and the fault
units; each of its records carries `runtime.version`, `config.hash`, `process.rss_kb`, `process.uptime_ms`,
`dispatch.queued`, the journal shipper's `ship.dropped` and `ship.failed`, and, when an event caused it,
`event.id`, `event.stream`, `event.kind`, `event.at`, `event.cause`, `correlation.id` and `wake`. The host
loop writes `loop.turn`, `journal.retry` and `effect.deferred`; those carry only the fields listed for them.

| Unit | Written when | Fields beyond the common ones |
|---|---|---|
| `dispatch` | a handler call ended; none for a call that returned no commands | `handler`, `task.mode`, `duration_us`, `commands.emit`, `commands.emit_to`, `commands.effect`, `commands.schedule`, `outcome` (`ok`, `error`, `refused`, `panic`, `quarantined`), `panic.message`, `stall.count` |
| `effect` | an effect completed, by any outcome | `task`, `effect.kind`, `effect.key`, `effect.idempotency_key`, `effect.outcome`, `effect.journaled`, `effect.requested_at`, `effect.deadline_at`, `effect.attempt`, `effect.detail` (failed or lost only), `effect.cpu_us`, `effect.read_calls`, `effect.children.<program>`, `duration_ms` (request to outcome) |
| `effect.refused` | a request was not made | `handler`, `effect.kind`, `effect.key`, `outcome` (`refused`); for an input over the bound also `effect.refusal` (`input_over_bound`), `effect.input_bytes` and `effect.input_max`; for a second request under a key already in flight, `effect.in_flight` (the first request's id) |
| `effect.deferred` | the effect's class was at its cap when the host offered it | `task`, `effect`, `class`, `class.in_use`, `class.cap`, `class.deferred_total`, `waits_for` (`<class>.slot`) |
| `quarantine` | a stream was set aside | `handler`, `quarantine.reason`, `outcome` |
| `poison.set_aside` | a poison recheck found a row written under the handler name `scheduler` (a commit the store refused), once per event | `stream`, `poison.event`, `poison.message` |
| `watchdog.restart` | a marker from the previous process was found | `event.id`, `event.stream`, `handler`, `stall.count` |
| `loop.turn` | a turn passed its time budget, and again when that turn ended | at the overrun: `outcome` (`overrun`), `turn.elapsed_ms`, `handler.in_flight`, `turn.step`, `turn.step_of`, `turn.step_ms`; at the end: `outcome` (`ok` or `error`), `turn.elapsed_ms`, `turn.longest_step`, `turn.longest_step_ms` |
| `journal.retry` | a commit was answered "cannot tell" | `journal.retry_in_ms`, `journal.retries_total`, `error` |
| `offload.spill` | `what`, `offload.depth`, `offload.cap`, `offload.spilled_total` |
| `wake.sweep_found` | `task`, `wake.reads`, `wake.lost`, `wake.sweep_found_total` |

A `dispatch` with outcome `ok`, a succeeded effect that was not journaled and started no child, and every
`effect.deferred` are routine: they are measured but written only when `SPIRA_RUNTIME_LOG_DEBUG` is set. A
handler call that returned no commands writes no record.

## How it fails

### Engine behaviour

**A handler panics.** The engine catches the panic, clears the in-flight marker, writes a `dispatch` record
with outcome `panic` and the message, and journals a poison row for the event's stream. Later events on that
stream are not dispatched; its ticks are parked and tried again at each poison recheck, every 5 minutes.
Other tasks run. Removing the poison row clears it at the next recheck.

**A handler hangs.** No kick reaches the unit manager, which kills the process after 30 seconds. The next
process finds the marker, writes `watchdog.restart`, and counts one stall for that event and handler. When
the count reaches `SPIRA_RUNTIME_STALL_LIMIT` the stream is quarantined as above with the reason `stalled N
times in <handler>`.

**An effect passes its deadline.** The host times the runner from the moment a worker starts it, so time
spent queued for a worker is not charged. At the deadline the effect is completed as timed out: the
requesting task receives `effect.timed_out` with an empty body, and the class permit is given back at once.
The runner is not interrupted: its worker thread runs the call to its end and the result is discarded. The
engine also completes as timed out any running effect whose journaled deadline has passed, on its next
tick.

**A restart with effects open.** The engine relaunches none of them. Each is completed at boot and its task
receives `effect.timed_out` with the body `lost at restart`; whether it ran is unknown. A watcher asks again
for a lost `watch.publish`, less whatever it has since published differently. Reconciler remedies and mail
check the effect ledger first, so one that did run is not run twice.

**A halt.** From the turn that applies `scheduler.halted`, each work-plane effect of a task in mode `act`
is journaled as `effect.held` on the stream `scheduler.halt` and not run. Probes, signal-plane effects and
`watch.publish` run. `EmitTo` events are still delivered. On `scheduler.resumed` the held effects are
requested in the order they were held. The halt and the held list are journaled, so they survive a restart.
An effect whose input is over 1 MiB is refused, not held.

### Other conditions

| Condition | What is seen | What clears it |
|---|---|---|
| A key unresolved or empty where required, a container cap over its ceiling, or an override naming no declared task | exit 1 at start naming the key or task | setting the key |
| `XDG_RUNTIME_DIR` unset | exit 1: the marker cannot be opened | a user session |
| The store does not answer at boot | after 60 s of journal boot, or 100 s in all, a stamped line naming the step (`journal boot`, `store::start`, `declare_tasks`), how many journal reads the last boot attempt had answered and the read it was waiting on; exit 1; the unit restarts | the store service running |
| The store answers "cannot tell" on a commit | the turn is retried 50 to 500 ms apart with a `journal.retry` record | the store answering |
| The store refuses a commit | the stream is quarantined under the handler name `scheduler` | fixing the refused row |
| Store views cannot be installed | `no store views, no store change wakes a task`; no `store.changed`; other causes still run their rows | restart |
| No broker configured | `nothing will be published` once per publisher; effects still succeed | configuring a broker |
| A mailbox directory cannot be watched | one line on stderr; that mailbox is left out | restart with the directory present |
| The SMTP listener cannot bind | said once; the source stays dormant | restart |
| The forge budget is spent | no request is sent; each read fails with `the GitHub API budget is spent until <time> (epoch <reset>); <caller> made no request`, printed once per reset window and counted as `refused` | the reset time passing |
| A control request before the first turn | `cannot tell: no turn has run yet` | waiting |
| `repin` or `running` for a key no task pins | `restart` state, or refused: `<key> is not a key the scheduler pins per task` | restarting to take the value |
| New settings fail to build at re-pin | status `waits` reads `re-pin refused: …`; the old value stays | correcting the value |
| An effect with no runner | fails at once: `no runner for effect <name>` | a row that names it |

## How it is tested

Unit tests sit beside the code. The ones in `lib.rs` build the settings with and without overrides and render what `check-config` prints.

The integration binary `tests/it/main.rs`, behind the `integration` feature, holds one module per task and
watcher, driven through `runtime::taskrig::TaskRig` with a memory journal and a virtual clock, plus modules
for start causes, restart, status, re-pin, state rows and `check-config`. Tests that need their own process
settings or a real loop are separate targets, among them `sources_on_the_loop.rs`, `store_quiet_tick.rs`
and the `world_*.rs` snapshot tests.

The doubles are scripted units, a fake store behind a real socket, a TLS test client for the SMTP listener,
and temporary directories. The forge, the broker and the unit manager's bus are not exercised for real.
