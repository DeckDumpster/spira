# Runtime tasks

The scheduler process (`spira-runtime`) hosts every periodic and event-driven job of the harness as a
**task**: a named handler registered with the event engine of the `runtime` crate. This document is the
catalogue of those tasks. The engine itself (journal, timers, effect pools, halt) is described in
[runtime.md](runtime.md); this page says what each hosted task is for, what starts it, what it reads and
writes, which library crate holds its logic, and what happens when it fails.

## What a task is

A task is one row of type `task_kernel::Task`, declared by the group crate that owns its logic
(`tasks-sentinel`, `tasks-intake`, `runtime-watchers` and the rest). No file lists every task: the
service composes the groups it depends on, and a row declares everything the host needs to know about
the task without running it:

- **`name`:** The dotted or hyphenated name the task registers under, for example `hel.sweep` or `sentinel-call`. It is the name its `task.toml` declares, the name used in `SPIRA_TASK_MODE_OVERRIDES`, and the name in the scheduler's status output.

- **`reads`:** What the task reads from the control store, as key prefixes, so the engine can wake it on a change (see below).

- **`plane`, `signal`:** Which effects keep running through a halt (see below).

- **`boot`:** The tick a cause wakes the task with: an id, the task's stream, and the tick kind. The first one after a start carries the boot body. Starting the process runs none.

- **`cadence_ms`:** The least time between two ticks. For a calendar task it is the first elapse.

- **`topics`:** MQTT filters (`+`, `#`). A message on a topic one selects runs the task, which reads it from `Ctx::delivered`. A run carries the newest payload of each topic heard since the last run, not each message, so a declared topic states what stands (a retained value), never one-shot events.

- **`effects`, `runners`:** Every effect or probe name the handler may ask for, and the function that runs each one.

- **`keys`:** Every configuration key building the task reads. `Settings::from_lookup` reads exactly these, so an undeclared key cannot be read and an unresolvable one refuses the boot.

- **`build`:** Builds the `runtime::Registration` (the handler plus the row codec for its carried state).

`spira-runtime`'s `groups::all()` walks the rows of every composed group in `groups::GROUPS` order.
`runtime_host::Composition` registers them and declares their ticks, so a task
that has a row is a task a cause can wake. A group names what it asks of the service in a `Host` trait over
the effects (and, for `runtime-watchers`, a `Config` trait over the settings); the service implements them in
`spira-runtime/src/hosts/`.

### The handler shape

A handler is pure. It receives one event and a projection of its own stream, and returns commands
(`runtime::event::Command`). It performs no IO itself. The shapes the task modules share are:

- **Tick, observe, decide, act.** A tick asks for one **probe** (a memory-only read that is never
  journaled) and arms the next tick with a `Timer`. The probe's answer is a snapshot. A pure `decide` over
  the snapshot and the **carry** (the task's state, read back from its own stream) returns the writes as
  **effects** (journaled requests with a deadline and an idempotency key). The carry is emitted only when
  it changed, so an idle tick journals nothing.
- **Machine.** The same, plus long legs that run as transient units. The task starts a unit with the
  shared `unit.start` effect and the leg ends when the `unit.ran` source reports the unit's exit. The carry
  names the phase, and every move is checked against the task's transition table.
- **Calendar.** The tick is the next elapse of a calendar expression (`runtime::calendar`), optionally with
  a seeded jitter. Timers live in memory, so the carry records the last fire and the first tick after a start fires one
  catch-up pass when a slot was missed across a restart.
- **Source-driven.** No timer of its own: the task hears an event that a **source** submits.

The shared plumbing lives in `task-kernel`: `akit.rs`, `kit.rs` and its `hosted!` macro, `pattern.rs` and `flow.rs`.

### What triggers a task

- **Start:** Nothing runs because the process started. A row runs when a cause delivers: a retained topic, its files (each delivered once at start), the store views' first load, a unit's end, its period, or a restored `Due`.

- **Interval:** The handler arms `Command::Timer` one cadence ahead. One timer is pending per (stream, tag); arming again replaces it.

- **Calendar:** The cadence key holds a calendar expression; the handler arms the next elapse.

- **Store change:** `reads: Reads::Only(prefixes)` registers a `runtime::Wake` with `polls: false`: the task runs when the `store.changed` source reports a change under a prefix, or at a time it asked for with `Command::Due`, and otherwise does not poll. `Reads::Polled(prefixes)` wakes it early on a change, at most once per cadence, and keeps its own timer. `Reads::None` and `Reads::Undeclarable(reason)` register no wake.

- **Another task:** `Command::EmitTo` puts an event on another task's stream. The routes are fixed in `task-kernel`'s `akit.rs`: `call.wanted` goes to `sentinel-call`, `work.submitted` and `queue.step.cut_wanted` to both batchers, `queue.step.publish_wanted` to `publish`, `batch.settle_wanted` to `queue.step`.

- **A unit ending:** `unit.ran`, submitted by the units source, for a unit the task started. A row that declares a unit instead hears `unit/<name>/ran`, retained and published by `unit-run`, so an end made while the scheduler was stopped reaches it at start.

- **A topic:** A message on a topic the row's `topics` select, and each retained value at every subscribe. A message that arrives while an effect of the task is in flight runs it once the effect ends.

- **A ref move:** `ref/<repo>/<refname>`, published by the component that moved the ref. No row watches a ref file, so a move nothing publishes runs nothing: a builder's own commits, a branch made or deleted outside the movers, and a fetch made by `dwarf`, `skew` or the `hel` command. The fetches, pushes and rebases of the queue, the runtime, `landing-pass` and `rebase-stale <bead>` publish what they move. A row names `LAND_REF_TOPICS` or `PUBLISH_REF_TOPICS`, spelled out per registered repository when it is built, or a static `ref/` filter.

- **A world stamp or stop:** `world/state` or `stop/#` in the row's `topics`. A write to the stamp, scoped-stop, hold or capacity-pause files wakes no row; the row still reads them.

- **A gate yield, no-verdict, queue throttle or lapsed claim:** `gate/+/yield/record`, `gate/+/+/noverdict`, `throttle/queue` or `claim/+/lapsed` in the row's `topics`. A write to `gate-yield/`, `noverdict/`, `queue-throttled` or `lapsed/` wakes no row.

- **A source:** `mail.arrived`, `margin.changed`, `wake.sweep_found` and the other source events.

No task is run on demand by name. The control socket can submit an event to a stream, which is how tests
and operator tools tick one.

### Modes, planes and classes

Each task declares its name and default mode in a `task.toml` beside its code. A task runs in its declared
mode unless `SPIRA_TASK_MODE_OVERRIDES`, a list of `name=observe|act` entries read once at boot
(`modes.rs`), names it; an override naming no declared task is refused at start-up and by
`spira-runtime check-config`. The build reads the `task.toml` files and generates the table the scheduler
iterates. In `observe` mode a
task's probes run and each effect is journaled as `effect.shadowed` without running. In `act` mode both
run.

A halt of the scheduler holds effects on the `Work` plane and lets effects on the `Signal` plane run, so a
stopped world can still page the operator. A row is `Signal` as a whole (`incident.probe`, `mail.wake`) or
lists individual effects in `signal`. `watch.publish` is on the signal plane for every task. An effect that writes the lifecycle
store, starts a unit or touches git may never be on it.

Each effect name runs under an effector class (the group's `CLASSES`, and the composition's for the effects no one group owns): `Store`, `Unit`, `Git`, `Forge`, `Host`,
`Container` or `Broker`. Each class has its own permit pool, so a slow class cannot take another's
permits. An effect with no class row is refused by a test rather than defaulted.

Several effects are shared rather than owned by one row (`groups::SHARED`): `watch.publish`, which holds a
task's standing conditions on a retained broker topic `watch/<row>/<subject>`, and the unit verbs
`unit.start`, `unit.stop`, `unit.restart`, `unit.facts` and `unit.start_installed`.

### How tasks fail, in general

These rules apply to every entry below. Each entry's **On failure** only adds what is specific.

- A handler that is not subscribed to `effect.failed` or `effect.timed_out` does not hear the failure. Its
  next tick observes the world again and decides afresh. This is the common case for the simple watchers.
- A handler that is subscribed gets the outcome as input to `decide`. An effect that was in flight at a
  restart is reported as lost, which is neither success nor failure; tasks that care name what they do
  with it.
- No task repeats a timed-out act without observing first (the group crates' tests drive their rows under
  timeouts to hold this).
- A `decide` that returns a refusal writes nothing. The reason is set as a field `<task>.refused` on the
  wide event of that dispatch.
- A handler that panics has its stream quarantined; the other streams continue.
- A configuration key that does not resolve refuses the boot of the whole process, naming the task.

## The groups

Each group crate declares its own rows in its `TASKS` list; the service composes them in
`spira-runtime/src/groups.rs`. The letters the catalogue below gives each task name its group.

| Letter | Group crate | Shared kit |
|---|---|---|
| `CORE` | `runtime-watchers`: the heartbeat and the service's own watchers | `runtime-watchers/src/rows.rs` |
| `a` | `tasks-sentinel`, `tasks-batcher`, `tasks-landing`: dispatch, gating, rounds, landing | `task-kernel`'s `akit.rs` |
| `b` | `tasks-reconcile`: reconcilers and alarms | `task-kernel`'s `kit.rs` |
| `c` | `tasks-sweeps` | `task-kernel`'s `kit.rs` |
| `d` | `tasks-watch`: watcher and alarm timers | `task-kernel`'s `pattern.rs` |
| `e` | `tasks-alert`: further watchers, written in the shapes of `d` | `task-kernel`'s `pattern.rs` |
| `f` | `tasks-intake`: fleet and intake | `task-kernel`'s `flow.rs` |
| `g` | `tasks-cockpit`: sources' shapes and the cockpit collector | `task-kernel`'s `flow.rs` |

The catalogue below is ordered by purpose, not by letter. The module of a task is
`<group crate>/src/<name with dots and hyphens as underscores>.rs`.

Below, "cadence" without a number means the interval comes from the named configuration key.
"Probe" means the read is not journaled.

## Sources

Sources are not rows. Each is a `runtime::sources::Source` that the host registers
(`runtime-host/src/sources/mod.rs`) and that submits events from outside the engine. None runs under
virtual time, where a scripted source stands in.

| Source | Backend | Event and consumers |
|---|---|---|
| `mail.arrived` | File watches on `new/` and `cur/` of every mailbox named in `SPIRA_MAIL_READERS`; one catch-up submit per mailbox with unread mail at start | `mail.arrived` on `mail/<mailbox>`; heard by `mail.wake` and `mail.answers` |
| `unit.ran` | The unit manager's completions: the user service manager over its bus, or the child-process backend | `unit.ran`; heard by every task that starts a unit |
| `submission` | A TLS mail-submission listener on the scheduler's loop, dormant when its address, certificate, key, password or sender is empty; delivers through the `mail` crate | `submission/<message id>`; no task subscribes to it |
| `store.changed` | The control store's watch feed | Keeps the in-process store views current and wakes rows by their declared prefixes |
| `margin.changed` | A long-poll on the review reader's change feed; dormant while `SPIRA_MARGIN_URL` is empty | `margin.changed`; heard by `margin-comments` |
| `topic.changed` | One MQTT subscription to the broker for every filter a row declares (`topics`); dormant while no row declares one. The broker says each retained value again at every subscribe | `topic.changed`, each running the rows whose filters select its topic, the message in `Ctx::delivered`; `topic.feed`, heard by `topic-feed` |

## Intake

These tasks turn something outside the harness into a bead, or file the bead that asks a persona to do
scheduled work. See [intake.md](intake.md).

### `intake.gh` (f)

**Trigger:** Wakes on an issue delivery (`forge.changed`) and on `planning/` and `lifecycle/`; no period. Dues it arms: the rate-limit reset, the 3 h deferral alarm, a failed or refused filing or read, a carried-open number no answer settled

**Reads:** Open issues of each registered repository through the forge; the content store for existing references; the world halt

**Writes or publishes:** Work beads for trusted issues, untrusted records for the rest, a seen note, the close of a promoted untrusted record, an operator digest mail, an operator mail for an unverifiable author; retained topic `issue/<repo>/<n>` per issue transition; conditions on `watch/intake.gh/<repo>` and `/all`

**Library:** `gh-intake`

**On failure:** A halted world decides nothing. A refused or failed filing is held as a condition from the next pass until the store shows the reference or the issue closes; a content-door refusal does not fail the effect. A repository with no `existing-issues` choice is held as a condition and not read. A run with no forge token fails the probe. A lost publish is asked again.

### `intake.gh_closeout` (f)

**Trigger:** Cadence `SPIRA_RUNTIME_GH_CLOSEOUT_SECS`; early wake on `gh-closeout/`

**Reads:** Count of pending closeout rows in the store

**Writes or publishes:** Comments on, and closes, the issue of each bead recorded as landed, superseded or dropped; removes the row

**Library:** `gh-intake`

**On failure:** A failed forge call leaves the row for the next tick. None pending, or a halted world, ends the tick.

### `intake.filings` (f)

**Trigger:** Cadence `SPIRA_RUNTIME_INTAKE_FILINGS_SECS`; early wake on `lifecycle/`

**Reads:** Each host in `SPIRA_FILINGS_HOSTS` over a remote shell: the files in its outbox

**Writes or publishes:** A builder bead per filing, or an appended section on an open one; then moves the file to the host's acknowledged directory; alarm condition on `watch/intake.filings/<host>`

**Library:** `filings-collect`

**On failure:** The order file, record, acknowledge, forget makes each step repeatable. A filing that keeps failing to parse alarms once per file. With no host configured every tick is a no-op.

### `intake.kit_bump` (f)

**Trigger:** Cadence `SPIRA_RUNTIME_INTAKE_KIT_BUMP_SECS`; early wake on `lifecycle/`

**Reads:** The crate registry named by `SPIRA_KIT_REGISTRY` over HTTP; the carried bumps per site

**Writes or publishes:** A bump bead per site for a new release, or an amended target on an open one

**Library:** `kit-bump`

**On failure:** Per-site failures are a wide-event field only. A version that is not semver fails the probe. An empty registry key makes every tick a no-op.

### `duties` (f)

**Trigger:** A change under `lifecycle/` or `duties/`, delivered with the keys that moved; one timer for the nearest deadline among the open duties; the first run after a start and a run delivered no key read every WAITING `item-state` duty once

**Reads:** Only the duties the moved item or duty concerns, and the item's lifecycle row; the deadlines for the timer

**Writes or publishes:** `mark-duty` through `spira-lc` (DUE when `item-state=<S>` holds, the overdue mark at the deadline), `duty/<owner>/<id>` retained with state, item, deadline and text and cleared when the duty is DONE or WITHDRAWN, one operator mail per overdue duty (`duties.mail`, its own effect, so a refused mail leaves the OVERDUE topic standing)

**Library:** `spira-lc`, `mail`

**On failure:** A refused mark (the duty moved first) changes and publishes nothing. Each run records `duties.evaluated` and `duties.pairs`.

### `incident.file` (f)

**Trigger:** Store change under `incidents/` only (no polling); a retry time it reports with `Due`; the store views' first load

**Reads:** Unfiled incident rows from the in-process store view

**Writes or publishes:** Files up to `SPIRA_INCIDENT_DRAIN_BATCH` incidents as beads per pass

**Library:** `incident`

**On failure:** A look or a pass the store did not answer is tried again after one minute. A halt holds the run until resume.

### `trigger.groom` (f)

**Trigger:** Cadence `SPIRA_RUNTIME_TRIGGER_GROOM_SECS`; `persona/groom/pass`

**Reads:** The store: open trigger beads and the graph-hygiene score; the world halt; when the last finished pass ended, from the topic and carried

**Writes or publishes:** One groomer bead with its lifecycle row

**Library:** `groomer`, `mimir-trigger`

**On failure:** Carries only the last finished pass. Files only when no trigger is open, the lane is admitted, and the score (READY, WORKING and REWORK rows plus landings since the last groom pass) reaches `SPIRA_GROOM_THRESHOLD`. The effect re-counts open triggers and refuses when one exists. A failed count is a skip; the next tick retries.

### `trigger.warden` (f)

**Trigger:** Cadence `SPIRA_RUNTIME_TRIGGER_WARDEN_SECS`

**Reads:** The store: open warden sweeps; the world halt

**Writes or publishes:** One warden sweep bead with its lifecycle row

**Library:** `mimir-trigger`

**On failure:** As `trigger.groom`.

### `trigger.mimir` (f)

**Trigger:** Cadence `SPIRA_RUNTIME_TRIGGER_MIMIR_SECS`; early wake on `planning/`; `persona/mimir/pass`

**Reads:** The store: elapsed time, landings and invalid-closed rows since the last retrospective

**Writes or publishes:** One retrospective bead for the Mimir rune with its lifecycle row

**Library:** `mimir-trigger`

**On failure:** As `trigger.groom`, with its own rule: files when the time since the last pass reaches `SPIRA_MIMIR_MAX_GAP_SECONDS`, or landings since then reach `SPIRA_MIMIR_LANDING_INTERVAL`, or any invalid-closed row exists.

### `cr-cadence` (CORE)

**Trigger:** Cadence `SPIRA_RUNTIME_CR_CADENCE_SECS`

**Reads:** The scheduled code reviews and the epoch the next is due

**Writes or publishes:** Stages the next review the morning after the last closes; conditions on `watch/cr-cadence/cr-<n>` (stale review) and `/all` (opening failed); an event on `/event` when one is staged

**Library:** `cr`

**On failure:** A failed open is held as a condition and retried on a later tick.

## Dispatch of dwarves

These tasks decide which rune gets a session and start it. See [dwarves-and-work.md](dwarves-and-work.md).

### `sentinel-call` (a)

**Trigger:** 60 s; early wake on `lifecycle/`, `readiness/`, `planning/`; `call.wanted` from `sentinel-pass` and the reconciler; `unit.ran` of a dwarf it started; `throttle/queue`

**Reads:** World halt and drain, release skew, capacity pause, live dwarves per rune from the unit manager, ready work per rune from the claim view, urgent and express work, the queue throttle stamp

**Writes or publishes:** Starts one transient unit per call (`sentinel-call.unit_start`); may stop the youngest reactive dwarf to free a slot for express work (`preempt`, logged by `preempt_log`); a metric per call

**Library:** `sentinel` (its pure plan)

**On failure:** A failed ready read is unknown, never zero, so no call is made on it. A failed start is not counted as a live slot. A started unit is carried in flight until its `unit.ran` or until the observe no longer lists it. A gate that refuses (halt, skew, capacity, ceiling) is noted only when the reason changes.

### `sentinel-pass` (a)

**Trigger:** 120 s; early wake on `lifecycle/`, `readiness/`, `planning/`, `deliveries/`; `unit.ran` of the landing or reflect unit it started

**Reads:** Content rows, lifecycle rows, ready counts, live units, holder liveness, landing status, strand classification, skew, and twelve watchtower detectors, all in one probe

**Writes or publishes:** Lifecycle events (holder dead, wait holds, ask withdrawn), holds and unholds, reclaim facts, closes of landed red trackers, labels and notes, stop of a dead-lease holder, a stop request for doomed stacked work, the landing unit (`sentinel-pass.landing_start` starts `landing-pass land`, the gated landing pass that screens handed-on branches and requests their gates, as one transient unit; refused while that unit is active or activating), the reflect unit, an ask to the Concierge, a `queue.starved` incident event, a phase metric; emits `call.wanted`

**Library:** `sentinel`, `dwarf`

**On failure:** Store writes are compare-and-set on the row version; a mismatch is a normal race and the next pass re-reads. `sentinel-pass.recompute_blocked` always fails, naming the store verb that does not exist. An unreadable row list makes no lifecycle decision that pass. An ask is refused while an open ask carries the same subject.

### `persona.ops` (f)

**Trigger:** Cadence `SPIRA_RUNTIME_PERSONA_OPS_SECS`, re-armed when a pass completes; `unit.ran` of its session; its own deadline timer; `persona/ops/pass`

**Reads:** The wanted sweep and its prompt from `persona/ops/pass` (each message, carried), the pause state, the world halt, the ops rune

**Writes or publishes:** Installs alert intake, writes the session brief, starts the ops session as a transient unit, stops it at the deadline, appends the ledger, prunes old sweep logs; condition on `watch/persona.ops/all` while the harness is red

**Library:** `dwarf` (`ops_sweep`), `release`

**On failure:** A tick in any state but idle is refused naming the state. A unit that never reports its end leaves the machine running, then stopping at the deadline. No wanted sweep, a halt or a missing rune ends the tick silently.

### `broker.exec` (d)

**Trigger:** Store change under `work-requests/` or `work-request-index/` only; the time a running request goes stale

**Reads:** Queued and running work requests

**Writes or publishes:** Takes a request, runs `spira-lc work-exec <id>` as a child under a time bound, and finishes the request

**Library:** `spira-store`

**On failure:** A runner that dies, is cut off at its bound or is lost to a restart leaves the request finished with exit 124 and the stage it reached. A request that is not queued is refused by the store, so it never runs twice. In observe mode requests stay queued.

### `readiness-dependents` (CORE)

**Trigger:** Store change under `lifecycle/` only; cadence `SPIRA_RUNTIME_READINESS_DEPENDENTS_SECS` as the minimum gap

**Reads:** Which records had an event since the carried store revision

**Writes or publishes:** Has the readiness of their dependents judged again; moves the carried revision

**Library:** `spira-store` (through `World`)

**On failure:** The revision moves only after the judging succeeded, so a failed pass is asked again.

### `claim-count` (CORE)

**Trigger:** Store change under `lifecycle/`, `readiness/` only

**Reads:** Live rows at or past their fourth builder claim, with how each earlier session ended

**Writes or publishes:** Condition on `watch/claim-count/<id>`

**Library:** `deciders/claim-count` (the scheduler reads the live list and hands it over)

**On failure:** Reports only; facts the scheduler could not fetch leave what is held and the next wake reads again.

### `supersede-duty` (CORE)

**Trigger:** Store change under `lifecycle/`, `readiness/` only

**Reads:** Every manual hold that is a supersede request, with its successor's state

**Writes or publishes:** Supersedes the bead when the successor landed, lifts the hold otherwise (`supersede-duty.act`); condition on `watch/supersede-duty/<id>`

**Library:** none (store through `World`)

**On failure:** The outcome of each act comes back to the handler and is reported; a failed act leaves the request standing.

### `skuld-drafts`

**Trigger:** Store change under `lifecycle/`, `planning/` only

**Reads:** Each bead with an event since the carried revision, and each request already held: lifecycle state, then title, priority, labels and draft dispositions

**Writes or publishes:** Condition on `watch/skuld-drafts/<request>` while the request is DONE with a draft neither filed nor declined (`skuld-drafts.observe`); the line says when drafts await a steward verdict, and OVERDUE once `SPIRA_STEWARD_DEADLINE_SECS` has passed since they were ready

**Library:** none (store through `World`)

**On failure:** The first pass takes the head as its baseline; a request that cannot be read keeps its condition.

### `steward-change`

**Trigger:** Store change under `lifecycle/`, `planning/` only

**Reads:** Every SUBMITTED, CERTIFIED and IN_DELIVERY row the brief at its tip selects, and each landed item among what changed or is still owed: steward facts, title, priority, repo

**Writes or publishes:** Files a steward pass per selected tip (`steward-change.act`); condition on `watch/steward-change/<item>` once `SPIRA_STEWARD_DEADLINE_SECS` passes with no verdict; records each selected landing with whether it had captures

**Library:** `git` for the brief and the diff

**On failure:** An express or hand-landed item is passed after LANDED and never held; the landing paths, not this task, keep a tip out.

## Gating

These tasks screen submitted work and run the per-branch gate. See [gates-and-tests.md](gates-and-tests.md).

### `sift` (a)

**Trigger:** 60 s; early wake on `lifecycle/`, `planning/`, `batches/`

**Reads:** Per repository whose land mode is `queue` or `queue.local`: submitted and certified rows, the open round, branch tips, and per candidate the merge result, patch id, stack and identity diff from git

**Writes or publishes:** Fetches the base; writes an evidence note then a send-back (`GateRed`), a recorded pass (`Sifted`), or a supersede of a duplicate; emits `work.submitted` to the batchers for each passed bead

**Library:** `sift`

**On failure:** A failed fetch refuses that repository's pass. A send-back waits until its note landed; a failed note holds the bead instead. Send-backs are capped at three per bead; a conflict is never counted. Store writes are compare-and-set, so a moved bead fails harmlessly.

### `gate.worker` (a)

**Trigger:** 30 s; `gate/#` jobs; `unit.ran` of a gate unit it started

**Reads:** The local gate queue and the admission slots

**Writes or publishes:** Claims a job, starts the gate as a transient unit, keeps the newest output files, files the verdict (`complete`), discards a job it should not hold, recovers a slot after a restart

**Library:** `gate-worker`, `landing-pass`

**On failure:** Each slot is single-flight. A job already claimed is refused. A slot whose leg was lost is recovered by `gate.worker.recover`.

### `watch.pass_rate` (e)

**Trigger:** 900 s

**Reads:** The gate-timing ledger over a trailing window

**Writes or publishes:** A mail to the Concierge when the failure rate crosses the limit, in either direction (signal plane)

**Library:** none (file read), `mail`

**On failure:** A missing ledger reads as healthy. An unchanged state sends nothing.

## Rounds and landing

These tasks cut rounds, certify them, land the result and publish it to the forge. See
[rounds-and-landing.md](rounds-and-landing.md).

### `batcher.local` (a)

**Trigger:** 30 s; early wake on `lifecycle/`, `planning/`, `batches/` and `gate/#` jobs; `work.submitted` from `sift`; `queue.step.cut_wanted`; `unit.ran` of its legs

**Reads:** Per `queue.local` repository: the certified pool, open rounds, the pause state, leg units

**Writes or publishes:** Fetch and assemble of the round tree, the round record, the test-selection corpus leg, staging, certify and image-build legs as units, per-bead certify events, the landing, ejects of red members, withdraw of members that conflict two cuts running (`Returned(batch-conflict)`, with a `send-back` fact and a note naming git's conflicting files, the base, the members ahead and the round), rebase of stale branches, promote or abandon of a round, re-drive of an orphan, incident filings, close of superseded red beads, pause with its ask and alarm; emits `queue.step.publish_wanted` after a landing

**Library:** `batcher-cut`, `batcher`, `queue`, `round-vm`

**On failure:** Single-flight per repository. Each write refuses on a state mismatch (a member not in the round, a bead no longer certified). A leg lost with its unit is re-driven once per orphan, then filed. A failed pause alarm, pause clear or landed-registry clear is tried again on the next tick. A failed close of superseded reds never blocks the landing.

### `batcher.forge` (a)

**Trigger:** 30 s; early wake on the same prefixes; `work.submitted`; `queue.step.cut_wanted`; `unit.ran` of its legs

**Reads:** Per `queue` repository: the pool and the open batch

**Writes or publishes:** Arms the forge merge queue, assembles the batch, withdraws a conflicting member as `batcher.local` does, runs the corpus leg, opens the batch pull request, captures screenshots, writes the verdict record, notes left-out beads, files incidents; emits `batch.settle_wanted`

**Library:** `batcher-cut`, `batcher`

**On failure:** Opening refuses a moved member, foreign commits or a batch already open. Screenshots are best effort. A disabled repository or an open batch being settled leaves only the probe.

### `queue.step` (a)

**Trigger:** 120 s; early wake on `batches/`, `lifecycle/`; `batch.settle_wanted`; `unit.ran` of its judgement leg

**Reads:** Per `queue` and `queue.local` repository: the open batch, its pull request and check status from the forge, the standing publish record

**Writes or publishes:** Lands a green batch, closes its beads, pushes, closes or reruns pull requests, cancels runs, ejects a red member, runs the judgement leg as a unit, files a fix-forward bug, notifies by mail, writes queue records; publishes the retained topic `pr/<repo>/<n>` for a batch pull request right after reading it (opened, failed with the failing checks, green, merged, closed; only on a change); emits `queue.step.cut_wanted` and `queue.step.publish_wanted`

**Library:** `queue`, `forge`

**On failure:** A busy repository is skipped, not failed. The land is compare-and-set on the batch state. A run is rerun at most once. A batch the Concierge claimed is left alone.

### `publish` (a)

**Trigger:** 1800 s; early wake on `batches/`, `lifecycle/`; `queue.step.publish_wanted`

**Reads:** Per `queue.local` repository that publishes: the publish record, the forge branch, the pull request and its checks

**Writes or publishes:** Pushes the publish branch, opens the publish pull request, starts or reruns CI, settles a green one by pushing the forge branch, closes or retires a stale one, cancels runs, writes the record, notifies by mail; publishes the retained topic `pr/<repo>/<n>` for a publish pull request right after reading it

**Library:** `queue`, `forge`

**On failure:** A busy queue lock, a pull request that is not open, or checks that are not green make the settle wait for the next tick. A non-fast-forward push refuses. A rerun is tried once.

### `landing` (a)

**Trigger:** No period; woken by `lifecycle/`, `planning/`, `spira/` branch files and a `pull_request` delivery (`deliveries/`, `readiness/` and `locks/lifecycle/` are looks and wake nothing); 90 s minimum gap and retry after a failed effect

**Reads:** Per repository whose land mode is `pr` (this task is `landing-pass --pass`; the gated landing pass of the other modes, `landing-pass land`, is started by `sentinel-pass`): `spira/*` branches whose bead is handed on, and each pull request's state

**Writes or publishes:** Rebases, confines and force-pushes the branch; opens the pull request and enables auto-merge; records merged, closed or content-on-base deliveries; reopens, notes, requeues; asks the Concierge when a rebase is refused or loops

**Library:** `landing-pass`, `forge`, `hel`

**On failure:** A delivery whose change is not in force on the base is an effect error. A force push refuses on a lease mismatch. A rebase refuses under a live holder. An ask is refused while one with the same subject is open.

### `roundvm.section` (c)

**Trigger:** Its files and the deadlines it arms; at least 300 s apart

**Reads:** Certification pass rows, the pool state file, the store

**Writes or publishes:** The `VmPool/pool` section in the store, only when the reading changed or the last publish is older than half the section's maximum age

**Library:** `round-vm`

**On failure:** A failed publish is asked again on the next tick that measures a difference.

### `deploy.verdict` (CORE)

**Trigger:** No period: `forge.changed` push and check deliveries, and the give-up time it arms per queued commit

**Reads:** Deploy state after each forge tip move, and the home repository's newest daily acceptance run

**Writes or publishes:** A note to the operator for a failed or not-live deploy (signal plane); condition on `watch/deploy-verdict/<repo>` until a later deploy succeeds

**Library:** none (`World` and `forge`)

**On failure:** Gives up on a deploy verdict after `SPIRA_PR_DEPLOY_GIVEUP`. A successful deploy is a topic only, never mail.

### `publish-backlog` (CORE)

**Trigger:** Cadence `SPIRA_RUNTIME_PUBLISH_BACKLOG_SECS`, plus a recheck timer

**Reads:** Per `queue.local` repository: commits the forge has not seen and the age of the first

**Writes or publishes:** Condition on `watch/publish-backlog/<repo>` while over the count or age limit, or while it cannot measure

**Library:** none (git through `World`)

**On failure:** A tick that cannot measure says so once. Only a crossing is announced.

### `overrides` (CORE)

**Trigger:** Its files at start; the land leg's end on `unit/<name>/ran`; cadence `SPIRA_RUNTIME_OVERRIDES_SECS` as a backstop

**Reads:** The declared override files under `SPIRA_OVERRIDES`; a change to one, or to a config layer, also wakes it

**Writes or publishes:** Runs the overrides apply pass, which holds each unlanded override in place and retires those whose bead landed; condition on `watch/overrides/all` while it fails

**Library:** none (child script through `World`)

**On failure:** With no override declared, or nothing the pass reads changed since the last success, it starts nothing. A failure is held as a condition until a pass succeeds.

### `watch.mend` (d)

**Trigger:** 120 s; early wake on `mendings/`, `history/`

**Reads:** Mendings past their deadline, beads mended more than twice in a day, scoped stops whose bead condition is met

**Writes or publishes:** Appends alarm lines to the mend-watch log; lifts a scoped stop whose condition is met

**Library:** `spira-store`

**On failure:** A breach already in the carry is not written again. A stop with a free-text or unparsable condition is kept, with the reason logged.

## Detection and repair

These tasks watch the harness itself, raise conditions and alarms, and apply bounded remedies. See
[detection-and-repair.md](detection-and-repair.md).

### Reconcilers

#### `reconciler` (CORE)

**Trigger:** a pass runs on a change a row declares; a backstop pass (`Duty::Backstop`) when no pass of any cause has run for `SPIRA_RUNTIME_RECONCILER_BACKSTOP_SECS`, which finds what a lost event hid, free disk and untagged images included; wakes on `lifecycle/`, `readiness/`, `batches/`, `planning/`, `gates/`; a `forge.changed` job delivery, whose queued kind arms a deadline `SPIRA_STRANDED_RUNNER_MIN_AGE` later and whose started or completed kind disarms it

**Reads:** The rows' own observations

**Writes or publishes:** Each row's step; emits `call.wanted` for the reconciler rune

**Library:** `reconciler`, `reconciler-engine`

**On failure:** What the pass remembers, the armed deadlines included, is journaled only when it changes. The stranded-run check reads the forge only for a repository whose deadline has fallen due; a pass caused by anything else reads nothing for it.

#### `reconciler` (CORE), the row engine it hosts

**Trigger:** A change under a prefix, file or forge kind a registered row declares, the end of a unit a row reads, and the task's backstop period, which runs every row

**Reads:** The row engine's record under `reconciler/rows/`, through `spira-lc`

**Writes or publishes:** A row's own step, and an incident for a gap its steps do not close

**Library:** `reconciler_engine::table`

**On failure:** The pass fails and the next wake retries it; the record is read again at the next start

#### `hold-sweep` (CORE)

**Trigger:** A change under `lifecycle/`, `readiness/`, `planning/`, a `spira/` branch ref or a diagnosing agent's verdict file (`locks/lifecycle/`, `history/`, `deliveries/` and `asks/` are looks and wake nothing), or the earliest time it armed for a standing hold

**Reads:** The holds, their mailboxes and the diagnosis verdicts

**Writes or publishes:** Lifts, nudges and files for held beads through `spira-lc`; the sweep's events and log; the last-run record `hold-sweep.json`

**Library:** `reconciler`, `reconciler-engine`

**On failure:** A sweep that cannot read its inputs records that and acts on nothing.

#### `suspension-reminders` (CORE)

**Trigger:** A change under `lifecycle/` or to the control file `SPIRA_CTRL` (`deliveries/`, `readiness/` and `locks/lifecycle/` are looks and wake nothing)

**Reads:** Suspensions whose `until` date has passed or whose owner has landed

**Writes or publishes:** One reminder mail per suspension; the book of reminders sent

**Library:** `reconciler`

**On failure:** A reminder whose mail fails or is lost is unsent and goes again at the next wake.

#### `flow.watch` (CORE)

**Trigger:** No period. Wakes on `lifecycle/`, `planning/`, the bead-stage checkpoint, the `slots` samples and `world/state`; arms a deadline for a grace ending and for the instant a reading next changes by time alone. Looks are at least `SPIRA_RUNTIME_RECONCILER_BACKSTOP_SECS` apart, but for a grace ending

**Reads:** Flow series: backlog trend, stage velocity and dwell, round health, idle capacity, sentinel overrun, rework rate

**Writes or publishes:** A `reconciler-status` row per verdict; one mail to the Concierge per confirmed gap

**Library:** `reconciler-flow`, `reconciler-engine`

**On failure:** A look that fails is taken again one look gap later. A metrics-store outage or a long sentinel pass on an otherwise quiet system is seen at the next wake. Kinds in `SPIRA_RECONCILER_SHADOW_KINDS` are judged but not mailed.

#### `lifecycle.section` (b)

**Trigger:** Cadence `SPIRA_RUNTIME_LIFECYCLE_SECTION_SECS`; early wake on `lifecycle/`

**Reads:** Nothing itself: the store decides

**Writes or publishes:** Asks the store to publish its `lifecycle` section (a probe, since the store gates the write itself)

**Library:** `spira-store`

**On failure:** The store answers `published: false` when its own floor has not elapsed. The section goes stale after its maximum age if the task stops.

#### `content.close` (b)

**Trigger:** Cadence `SPIRA_RUNTIME_CONTENT_CLOSE_SECS`; early wake on `lifecycle/`, `planning/`

**Reads:** Lifecycle rows that are terminal while their content bead is open, from a cursor

**Writes or publishes:** A skew check, then one content close per bead

**Library:** `spira-store`

**On failure:** A failed skew check holds the batch. One close per bead, so one failure does not hold back the rest. A close that was held, failed or was lost at a restart is named by the scan of the next moved head. No pass reads the whole store; that sweep is the operator's `spira-lc reconcile-content --apply`.

#### `heimdall.watch` (b)

**Trigger:** Cadence `SPIRA_RUNTIME_HEIMDALL_WATCH_SECS`

**Reads:** Scheduler status over the control socket, store conditions, the bead mirror's age in the wiki checkout, one connect to the broker

**Writes or publishes:** Raises, refreshes and clears `heimdall`-owned conditions in the store; retained `alarm/<key>` topics on the broker; a fallback alerts file under `<run>` while the store is unreachable; a `broker-down` condition and one operator mail per broker outage

**Library:** `heimdall`

**On failure:** A condition list that times out means saturated, not unreachable: due raises are held for the next pass. With the store unreachable it still sends alarm topics and carries the raise.

### Incidents and alarms

#### `incident.alarms` (b)

**Trigger:** No period. Changes under `telemetry/sections/` and to the alarm attempt record, and the Alarms section's target latency; woken runs are at least `SPIRA_RUNTIME_INCIDENT_ALARMS_SECS` apart

**Reads:** The store's section snapshot and the alarm attempt record

**Writes or publishes:** Pages the operator by mail with a maildir fallback, asks the floor question (all signal plane); appends the attempt record; publishes its status section

**Library:** `incident`, `reconciler-engine`, `mail`

**On failure:** The page runner records its own attempt, so a page and its record cannot diverge. A floor ask lost at a restart is asked again; any other lost effect changes nothing. A failed observe or publish is asked again `SPIRA_RUNTIME_INCIDENT_ALARMS_SECS` later. An invalid mailbox refuses.

#### `incident.settle` (b)

**Trigger:** Cadence `SPIRA_RUNTIME_INCIDENT_SETTLE_SECS`; early wake on `lifecycle/`, `planning/`

**Reads:** Open incidents and whether the fix each waits on has landed and is in the active release

**Writes or publishes:** Closes the incident with evidence, or writes a note then a label, and appends the incident log

**Library:** `incident`

**On failure:** The label follows only a successful note, so a failed note is retried whole. A close or note lost at a restart returns the incident to open; the note may then be written twice.

#### `incident.probe` (e)

**Trigger:** 3600 s; whole row on the signal plane

**Reads:** The newest probe attempt under `<run>`

**Writes or publishes:** One probe mail through the primary delivery path to the `alarms-probe` mailbox

**Library:** `incident`, `mail`

**On failure:** It refuses the fallback path by design, so a broken primary shows as a failed probe.

#### `heartbeat` (CORE)

**Trigger:** Cadence `SPIRA_RUNTIME_HEARTBEAT_SECS`

**Reads:** Nothing

**Writes or publishes:** An HTTP ping of `SPIRA_RUNTIME_HEARTBEAT_URL`

**Library:** `runtime`

**On failure:** With no URL the ping answers "no heartbeat url configured" and succeeds.

#### `inbox.notify` (e)

**Trigger:** 300 s

**Reads:** Every watcher log row and its read cursor, each row's health assertion, unit states, mail health

**Writes or publishes:** An operator alert when events reached no reader or a watcher stopped producing (signal plane); a standard-procedure match, its tool as a transient unit, the applied record, and a note to the Concierge (signal plane)

**Library:** `watchd`, `sop`

**On failure:** A refused send leaves the stamp unset, so the next pass asks again. The same procedure is not run a third time for one row. A mail-health read that cannot check fails the probe.

### Standing conditions on beads and asks

#### `bead-sweep` (CORE)

**Trigger:** Cadence `SPIRA_RUNTIME_BEAD_SWEEP_SECS`; early wake on `lifecycle/`, `readiness/`, `planning/`

**Reads:** One snapshot classifying every live bead as OK, BLOCKED, HELD, ASK or SUSPECT

**Writes or publishes:** Repairs an open bead that has no lifecycle row; conditions on `watch/bead-sweep/<id>`

**Library:** `sentinel`, `bead`

**On failure:** Failures are not heard, except a timeout; the next tick reads again.

#### `asks` (CORE)

**Trigger:** Cadence `SPIRA_RUNTIME_SWEEP_SECS`; early wake on `planning/`, `lifecycle/`

**Reads:** Open asks, and for each a fact that already settles it (its work bead is over, or a design it names is approved)

**Writes or publishes:** Condition on `watch/asks/<ask>-<hash>`; closes nothing

**Library:** none

**On failure:** Reports only. Pairs past the store row's bound are counted, not named.

#### `asks.verify` (b)

**Trigger:** Cadence `SPIRA_RUNTIME_ASKS_VERIFY_SECS`; early wake on `planning/`, `lifecycle/`

**Reads:** Open asks carrying a verify command; epics wrongly carrying the ask label

**Writes or publishes:** Runs each command as a child shell under `SPIRA_VERIFY_TIMEOUT`; on success closes the ask and withdraws it from its work bead; condition on `watch/asks.verify/<id>` for a mislabelled epic

**Library:** `spira-store`, `mail`

**On failure:** A command that fails or times out leaves the ask open. An already closed ask or a terminal work bead is a quiet no-op.

#### `design-asks` (CORE)

**Trigger:** Cadence `SPIRA_RUNTIME_DESIGN_ASKS_SECS`; early wake on `planning/`, `lifecycle/`

**Reads:** Design pages in draft or review, and the text of every open ask

**Writes or publishes:** Condition on `watch/design-asks/all` while a page has no ask or the pages cannot be listed

**Library:** none

**On failure:** Being unable to list the pages is itself the condition.

#### `brain-dirty` (CORE)

**Trigger:** Cadence `SPIRA_RUNTIME_BRAIN_DIRTY_SECS`

**Reads:** Uncommitted paths in the wiki checkout with their modification times, the `wiki.dirty` fact of `source-disk`, the program the scheduler hosts over a local socket (its facts are declared in `sources/source-disk.json`)

**Writes or publishes:** Condition on `watch/brain-dirty/all` while a path is older than `SPIRA_BRAIN_DIRTY_AGE`

**Library:** `deciders/brain-dirty` (the decision); `source-disk` (the read)

**On failure:** A program that exited or did not answer in 5 s fails that message by name; the condition is left as it was, the program is started again before the next message, and a message open at a restart reaches the row as "lost at restart".

#### `writer-grants` (CORE)

**Trigger:** `serve/spira-lc`, the release's activation lock, `serve/writer-grants`; at most once per `SPIRA_RUNTIME_WRITER_GRANTS_SECS`

**Reads:** The verdict the store server holds on the content writer's grants, and whether an activation is under way

**Writes or publishes:** Condition on `watch/writer-grants/all` while a grant is lacking or unreadable

**Library:** none

**On failure:** Unreadable grants are the condition, except while an activation is under way.

#### `wake-audit` (CORE)

**Trigger:** Cadence `SPIRA_RUNTIME_SWEEP_SECS`; `wake.sweep_found` from the engine

**Reads:** The engine's reports of runs that found work on the sweep alone, which means a wake was missed

**Writes or publishes:** An event on `watch/wake-audit/event`, once per cause per process: the store source lost a change, or a row's declared reads did not cover what it decides from

**Library:** none

**On failure:** It has no effect of its own besides the publish.

### Watches on the host and the pipeline

#### `watch.tower` (d)

**Trigger:** 1800 s; `gate/#` jobs; gate yields, no-verdicts, `throttle/queue` and lapsed claims

**Reads:** The pipeline's vital signs in one long probe (deadline 330 s)

**Writes or publishes:** Says the sweep retained on `persona/ops/pass` (wanted with its prompt, or nominal), raises one deduplicated alarm per escalation on `alarm/<reference>`, clears ended ones, runs the drain check while draining, appends its log

**Library:** `watchtower`, `incident`

**On failure:** A halted world says no sweep and raises nothing. An alarm whose cause the control plane suspends is refused. Only a positive reading clears an alarm.

#### `watch.throughput` (e)

**Trigger:** 60 s; early wake on `lifecycle/`, `batches/`

**Reads:** Per repository: unheld beads waiting to land and since when, the last landing on the landing ref, round records, abandoned rounds, passing-versus-landed ratio

**Writes or publishes:** One express P0 incident per stall episode; removes round record files for rounds the store has ended; conditions on `watch/throughput/<repo>` and `/all`; a dependency wait as an event on `/event`

**Library:** `incident`, `spira-world`

**On failure:** A count that cannot be read files nothing and is held as BLIND once it has lasted the stall bound. A store read that fails inside an activation's restart window says nothing. A record file naming a round the store holds open is refused clearing and held by name.

#### `watch.transitions` (e)

**Trigger:** Cadence `SPIRA_TRANSITIONS_PERIOD`; `gate/#` jobs; `round/#`, whose `progress` is the delivery owner's heartbeat

**Reads:** Dwell per lifecycle state from the store, release activation records, owner heartbeats, pull request reads for `pr` repositories

**Writes or publishes:** One line in the transitions log when the table changed; `P0 STALL` and `P0 BLIND` conditions on `watch/transitions/<repo>` and `/all`

**Library:** `release`, `spira-world`, `landing-pass`

**On failure:** A failed or timed-out observe is BLIND, never an all-clear. Inside an activation's store-restart window an unreadable store is a log line only. A pass that cannot read keeps what it held.

#### `watch.perf` (d)

**Trigger:** 300 s

**Reads:** Latency of the store probes listed in the perf-probe file, with phases and top callers

**Writes or publishes:** Appends alarm lines to the perf-watch log and slow samples to the slow log, pushes a metric per probe, holds each alarm on `watch/perf-watch/<probe>`

**Library:** `perf-watch`, `spira-otel`

**On failure:** A timed-out probe is itself an alarm. A lost metric push is a gap in the series, not a failure. A malformed probe file refuses at boot.

#### `watch.refusals` (d)

**Trigger:** 3600 s

**Reads:** Refused lifecycle events over a trailing window, grouped into classes

**Writes or publishes:** Files one incident per class past its baseline, at most once per repeat window

**Library:** `refusal-watch`, `incident`

**On failure:** A failed filing is heard and the class is deferred to the next tick.

#### `watch.runtime` (d)

**Trigger:** 21600 s

**Reads:** Each repository's pinned Rust, Node and Python lines; upstream support tables over HTTP

**Writes or publishes:** Files a bump bead for an unsupported pin, pushes two metrics, appends a "cannot check" line to its log

**Library:** `runtime-watch`, `spira-otel`

**On failure:** A source that cannot be checked is logged, never silent. A pin whose bump is already live is not filed again.

#### `watch.skew` (d)

**Trigger:** 3600 s

**Reads:** The release in force against the landed base of each repository

**Writes or publishes:** An operator question when they differ and no hotfix is recorded; a log line when a refresh keeps being declined; a refresh (fetch, fast-forward, release build and activate) for checkout and release mode

**Library:** `skew`

**On failure:** An unsourceable configuration fails the probe as could-not-check. A `queue.local` repository is check-only: the refresh is never asked. A condition already in the carry is not escalated again.

#### `watch.sop_lint` (d)

**Trigger:** 3600 s

**Reads:** The standard-procedure shelf, linted; the world halt

**Writes or publishes:** Files one incident naming the lint findings

**Library:** `sop`, `incident`

**On failure:** Stateless; the incident reference deduplicates. A halted world decides nothing.

#### `watch.off_box` (e)

**Trigger:** a store revision, a ship-directory change or a deadline it armed

**Reads:** The control store's head revision, the newest shipped revision and its time, the last revlog drain's error, the oldest staged snapshot

**Writes or publishes:** Condition on `watch/off-box/all` while the shipped revision lags past its bound or the oldest snapshot is too old

**Library:** `state-store-sqlite`

**On failure:** A failed observe makes and clears nothing. Blind for longer than `SPIRA_LC_SHIP_MAX_AGE_SECS` it says `CANNOT TELL` once. A missing shipped marker is an error, never revision 0.

#### `watch.backup_age` (e)

**Trigger:** 900 s

**Reads:** Backup and restore-drill stamp files under `<run>` for each content database and the control store

**Writes or publishes:** A mail alert on a state change (signal plane)

**Library:** `mail`

**On failure:** No destination or no database configured reads as nothing to watch. An unchanged state sends nothing.

#### `watch.store_unit` (e)

**Trigger:** When the unit's state is delivered; no interval

**Reads:** The bead store unit's state from the unit manager

**Writes or publishes:** One operator alert when the unit is neither active nor activating and one clear when it is back (signal plane); condition on `watch/store-unit/all`

**Library:** `mail`

**On failure:** With `SPIRA_DOLT_DATA` empty no unit is installed and nothing is sent.

## Cockpit and operator surfaces

These tasks keep the operator's panes, mail and session alive. See [cockpit.md](cockpit.md) and
[messaging-and-law.md](messaging-and-law.md).

### `cockpit-tier-5s` (g)

**Trigger:** Cadence `SPIRA_RUNTIME_COCKPIT_TIER_5S_SECS`; early wake on `lifecycle/`, `readiness/`, `batches/`, `planning/`, `conditions/`, `asks/`, `mendings/`, `landed/`

**Reads:** Probes `now`, `slots` and the fast view group, in process, each under its own timeout

**Writes or publishes:** The merged key-value snapshot, retained on `cockpit/snapshot`; every pass also keeps the ops document current

**Library:** `cockpit-collect`, `cockpit-ops`

**On failure:** Only the instance named by `SPIRA_RUNTIME_COCKPIT_TIER_WRITE` may write; any other refuses. A probe that fails or times out is answered `stale` with its last good values when it has answered before in this process; when it never has, it is answered `error` or `timeout` with no values. A failed read is never 0. A failed publish drops the carried digest so the next pass publishes again.

### `cockpit-tier-60s` (g)

**Trigger:** Cadence `SPIRA_RUNTIME_COCKPIT_TIER_60S_SECS`; early wake on store prefixes including `edges/`, `stays/`, `telemetry/sections/`

**Reads:** Six probes: `inflight`, `well`, `repo_labels`, `strands`, `ratelim`, `goodput`

**Writes or publishes:** The same merged snapshot; one `slots` time-series row when a field changed

**Library:** `cockpit-collect`, `cockpit-ops`

**On failure:** As the fast tier. A slots sample that cannot be written is logged and the pass continues.

### `cockpit-tier-600s` (g)

**Trigger:** Cadence `SPIRA_RUNTIME_COCKPIT_TIER_600S_SECS`; early wake on `lifecycle/`, `readiness/`, `batches/`, `planning/`

**Reads:** Five probes: `core_detail`, `dup_refs`, `unsent`, `czar_triggers`, `hel`

**Writes or publishes:** The same merged snapshot

**Library:** `cockpit-collect`

**On failure:** As the fast tier.

### `cockpit.ensure` (g)

**Trigger:** No period. First look 120 s after the first wake, then on a change to a file it watches or an end of its unit, looks at least 60 s apart

**Reads:** The tmux socket and a few files and settings that are the cockpit's inputs

**Writes or publishes:** Starts the installed cockpit-ensure unit on the first tick and when an input moved

**Library:** `cockpit-ops`

**On failure:** The start is recorded when asked, so a failed run is not retried until an input moves. It never judges cockpit health itself.

### `concierge.ensure` (g)

**Trigger:** Its inputs moving; at least 600 s apart, the first look 60 s after the first wake

**Reads:** The Concierge session record, the process running in its directory, the session-hook settings file, the target of the release's `current` link, and whether the session reads its deliveries

**Writes or publishes:** Starts the installed Concierge unit when the session is gone or changed; one operator alert per episode in which the session is not reading (signal plane)

**Library:** `spira-sub`, `release`

**On failure:** A start that failed is not repeated under an unchanged observation. Whether to start, resume or refuse stays with the unit's own script.

### `mail.wake` (g)

**Trigger:** `mail.arrived` for a mailbox with a wake command; its own due timer; a sweep at the slowest back-off step; whole row on the signal plane

**Reads:** Each registered mailbox's unread count and age

**Writes or publishes:** Runs the reader's operator-declared wake command through the process port, after a settle window (`SPIRA_MAIL_SETTLE` seconds, or `SPIRA_MAIL_SETTLE_EVENT` when the newest mail is a machine event) so a burst is one wake; a mailbox registered with an empty command is read and never woken; being on the signal plane, the wake runs through a halt

**Library:** `mail`

**On failure:** Retries follow the `SPIRA_MAIL_WAKE_BACKOFF` steps. One retry chain per mailbox survives; the catch-up for unread mail at start resumes a chain a restart forgot.

### `mail.answers` (b)

**Trigger:** Cadence `SPIRA_RUNTIME_MAIL_ANSWERS_SECS`; `mail.arrived`

**Reads:** Replies in the reply window that are not yet marked complete, and unread mail

**Writes or publishes:** Notes the reply on the original and work beads, closes the ask, lifts the hold, records the answer, writes a refused or abandoned line to the Concierge maildir, appends its ledger, publishes mailbox state to the broker; an event on `watch/mail.answers/event` per refused step

**Library:** `mail`, `bead`

**On failure:** Every store act marks its step on success and `fail:<step>` on failure, so a re-offered effect is a no-op. A typed store refusal is reported, not retried. A broker out of reach is logged and the values go out on reconnect.

### `forge-hook`

**Trigger:** `funnel.state` only, from `tailscaled`'s own notifications; no timer

**Reads:** Whether Tailscale Funnel forwards `/github` to the `forge.changed` listener, as the source judged it from `tailscaled`'s status and serve configuration

**Writes or publishes:** Condition on `watch/forge-hook/funnel` while Funnel is not forwarding; the Funnel-returned cause to `forge.changed` (`forge-hook.funnel-returned`), once per return

**Library:** none (in-process)

**On failure:** Nothing reads Tailscale's state on an interval. A mapping edited without a `tailscaled` notification is heard at the next one or the next start; `spira-doctor` names a mapping that is absent or points elsewhere. The first state a start hears raises or clears but gives no cause: the listener reads the delivery log at its own start.

### `topic-feed`

**Trigger:** `topic.feed` only, from the `topic.changed` source; no timer

**Reads:** Whether the runtime is subscribed to the broker

**Writes or publishes:** Condition on `watch/topic-feed/broker` while it is not

**Library:** none (in-process)

**On failure:** While the broker itself is down the publish is held and goes out, then clears, on its return.

### `margin-comments` (CORE)

**Trigger:** `margin.changed` and `margin.unreachable` from the source; an overdue timer; a `Due` `SPIRA_RUNTIME_SWEEP_SECS` after a failed act

**Reads:** The review reader's change feed

**Writes or publishes:** Publishes each operator comment on the retained topic `review/<id>`; on a publish, runs the review unseal or says a design page published on `review/<id>`; condition on `watch/margin-comments/all` while an overdue feed is unreachable; an event on `/event` for a dropped act

**Library:** `margin-client`

**On failure:** That `Due` sweeps failed acts for another try.

### `submission-provision` (a)

**Trigger:** Its files, delivered once at start

**Reads:** The tailnet state, the certificate's remaining life, the submission settings, the firewall

**Writes or publishes:** Renews the certificate, sets empty submission settings, writes the password file, opens the firewall port, reloads the `submission` source; condition on `watch/submission-provision/all`

**Library:** `spira-submission`

**On failure:** A certificate that needs the operator is a note, not an error. Only empty settings are set. The reload is asked only when something was set or renewed.

## Housekeeping

These tasks reclaim disk, ship backups, prune history and keep mirrors current.

### `hel.sweep` (c)

**Trigger:** No period or calendar; woken by `lifecycle/`, `planning/`, `readiness/`, `deliveries/`, the files it reads and a `pull_request` delivery, and observes when its files are delivered at start

**Reads:** Per repository: `spira/*` branches, their rows, worktrees and pull request tips

**Writes or publishes:** Sends a finished branch onward, marks content already on the base, closes on land, archives a branch under `refs/archive/`, frees or orphans worktrees (with a tar salvage), prunes worktree metadata

**Library:** `hel`

**On failure:** The pass has a 900 s budget in its carry; the remainder is resumed at once by the due the stopped pass arms. A send re-checks its witness mid-way. An archive whose read-back differs is refused. A tick with a pass in flight re-arms only.

### `hel.reap_terminal` (c)

**Trigger:** Calendar `SPIRA_RUNTIME_HEL_REAP_TERMINAL_CALENDAR` with jitter; one catch-up pass

**Reads:** Worktrees and scratch entries of beads whose row is terminal

**Writes or publishes:** Destroys the worktree, removes scratch, prunes once per repository that lost one

**Library:** `hel`

**On failure:** Refuses a path outside the worktree root, a live holder or a working row. A symlink is unlinked, never followed. A halted world or a refused list leaves only the probe.

### `hel.reap_stale` (c)

**Trigger:** Cadence `SPIRA_RUNTIME_HEL_REAP_STALE_SECS`

**Reads:** Worktrees with no live holder, from the store and the holder records

**Writes or publishes:** Destroys each stale worktree; prunes only after a removal succeeded

**Library:** `hel`

**On failure:** The same refusals as `hel.reap_terminal`.

### `sweep.target` (a)

**Trigger:** 120 s

**Reads:** Free disk under the worktree root, idle build-output directories, stale foreign-cache run directories, hand-built targets under `SPIRA_HAND_TARGET_ROOTS`

**Writes or publishes:** Removes idle build output oldest first while below the floor; removes stale foreign runs and idle hand-built targets every tick

**Library:** `testenv`

**On failure:** Each removal re-checks at run time that the target is still idle and unheld. Failures are not heard; the next tick observes again. It runs while the world is halted.

### `sweep.reclaim` (c)

**Trigger:** Cadence `SPIRA_RUNTIME_SWEEP_RECLAIM_SECS`

**Reads:** The compile cache size, idle top-level temporary directories, the loose-object backlog of each repository and of the wiki checkout (`SPIRA_WIKI`, when set), log sizes

**Writes or publishes:** Trims the cache to its cap, removes idle temporary directories, runs git maintenance (loose objects and incremental repack), caps logs by copying the newest lines aside and truncating in place

**Library:** `reclaim`

**On failure:** A maintenance lock younger than 1200 s is an error for that repository and never stops the others; an older one is removed. Lines a log cap drops are not recoverable; everything else is rebuildable.

### `sweep.tsd` (c)

**Trigger:** Calendar `SPIRA_RUNTIME_SWEEP_TSD_CALENDAR`; one catch-up pass

**Reads:** Each time-series family's oldest row against its retention

**Writes or publishes:** Prunes one family per effect, by rewriting the file under the appenders' lock

**Library:** `tsd`

**On failure:** A family file replaced while pruning is left for the next pass. A row with an unreadable timestamp is kept.

### `sweep.archive` (c)

**Trigger:** Cadence `SPIRA_RUNTIME_SWEEP_ARCHIVE_SECS`

**Reads:** Session transcripts under the token-projects directory against their archive cursors

**Writes or publishes:** Stores each changed transcript compressed (a full copy, or appended frames), then appends the index

**Library:** none (in module, `sha2`)

**On failure:** A missing or mismatching cursor, a shorter source or a rewritten body makes the pass a full copy. An unreadable source is skipped. Nothing ever deletes a body.

### `mail.tidy` (c)

**Trigger:** Cadence `SPIRA_RUNTIME_MAIL_TIDY_SECS`; early wake on `planning/`

**Reads:** The operator mailbox against the state of each message's ask

**Writes or publishes:** Moves settled messages into the mailbox's archive

**Library:** `mail`

**On failure:** A rename of an already moved file is a no-op. A target outside the archive directory is refused.

### `lc.ship` (c)

**Trigger:** Cadence `SPIRA_LC_SHIP_SECS`

**Reads:** Counts of staged revlog runs, snapshots and snapshot sums in the control store's ship queue

**Writes or publishes:** Uploads each kind oldest first to `SPIRA_LC_BACKUP_URL`; writes `last-drain.json` after every pass

**Library:** `state-store-sqlite`

**On failure:** A drain stops at the first refusal so the retry is the same object. Any outcome returns the kind to idle and a request past its deadline counts as idle, so a lost outcome cannot wedge it. With no destination nothing is asked.

### `watch.dwarf_usage` (e)

**Trigger:** Cadence `SPIRA_RUNTIME_DWARF_USAGE_SECS`

**Reads:** Each live dwarf unit's control-group counters and the size of its worktree and build directory

**Writes or publishes:** Pushes the sample to the metrics store

**Library:** `spira-otel`

**On failure:** Measurement only. A refused push or a missing endpoint fails the probe and nothing else.

### `watch.unit_usage` (e)

**Trigger:** 60 s

**Reads:** The control-group counters of every unit of the harness user, per unit class

**Writes or publishes:** Pushes the sample to the metrics store

**Library:** `spira-otel`, `runtime`

**On failure:** As `watch.dwarf_usage`.

## Contracts with the other groups

- **Runtime** ([runtime.md](runtime.md)) provides the engine, the journal, the effect pools by class, the
  unit manager port, the calendar parser and the task rig the acceptance tests drive every row with.
- **Stores** ([stores.md](stores.md)) provide the lifecycle store's socket client, the `store.changed`
  feed and the in-process views that probes read through.
- **Configuration** ([configuration-and-releases.md](configuration-and-releases.md)) must register every
  key a row declares; a gap refuses the boot.
- **The simulator** ([simulator.md](simulator.md)) must hold a double for every effect of every row.
- Each task's real work is in the library crate named in its entry. The task module holds only the snapshot,
  the carry, `decide` and thin runners, and a static scan in the acceptance helpers refuses a task module
  that launches a process itself.
