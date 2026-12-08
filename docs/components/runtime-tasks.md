# Runtime tasks

The scheduler process (`spira-runtime`) hosts every periodic and event-driven job of the harness as a
**task**: a named handler registered with the event engine of the `runtime` crate. This document is the
catalogue of those tasks. The engine itself (journal, timers, effect pools, halt) is described in
[runtime.md](runtime.md); this page says what each hosted task is for, what starts it, what it reads and
writes, which library crate holds its logic, and what happens when it fails.

## What a task is

A task is one row of the table in `spira-runtime/src/tasks.rs`. The row type is `tasks::Task` and it
declares everything the host needs to know about the task without running it:

| Field | Meaning |
|---|---|
| `name` | The dotted or hyphenated name the task registers under, for example `hel.sweep` or `sentinel-call`. It is the name used in `SPIRA_TASK_MODES` and in the scheduler's status output. |
| `reads` | What the task reads from the control store, as key prefixes, so the engine can wake it on a change (see below). |
| `plane`, `signal` | Which effects keep running through a halt (see below). |
| `boot` | The first event, handed to the engine each time the process starts: an id, the task's stream, and the tick kind. |
| `cadence_ms` | The time from the boot tick to the next tick. For a calendar task it is the first elapse. |
| `topics` | MQTT filters (`+`, `#`). A message on a topic one selects runs the task, which reads it from `Ctx::delivered`. A run carries the newest payload of each topic heard since the last run, not each message, so a declared topic states what stands (a retained value), never one-shot events. |
| `effects`, `runners` | Every effect or probe name the handler may ask for, and the function that runs each one. |
| `keys` | Every configuration key building the task reads. `Settings::from_lookup` reads exactly these, so an undeclared key cannot be read and an unresolvable one refuses the boot. |
| `build` | Builds the `runtime::Registration` (the handler plus the row codec for its carried state). |

`tasks::all()` walks every family slice in `tasks::FAMILIES` order. `registrations()` in
`spira-runtime/src/lib.rs` and the boot list are both produced from it, so a task that has a row is a task
that boots.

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
  a seeded jitter. Timers live in memory, so the carry records the last fire and the boot tick fires one
  catch-up pass when a slot was missed across a restart.
- **Source-driven.** No timer of its own: the task hears an event that a **source** submits.

The shared plumbing lives in four places: `tasks/a/kit.rs` (family A), `tasks::b::kit` and its `hosted!`
macro (families B and C), `tasks/d/pattern.rs` (families D and E) and the helpers in `tasks/f.rs` (families
F and G).

### What triggers a task

| Trigger | How it is declared |
|---|---|
| Boot | Every row's `boot` event is submitted at process start. |
| Interval | The handler arms `Command::Timer` one cadence ahead. One timer is pending per (stream, tag); arming again replaces it. |
| Calendar | The cadence key holds a calendar expression; the handler arms the next elapse. |
| Store change | `reads: Reads::Only(prefixes)` registers a `runtime::Wake` with `polls: false`: the task runs when the `store.changed` source reports a change under a prefix, or at a time it asked for with `Command::Due`, and otherwise does not poll. `Reads::Polled(prefixes)` wakes it early on a change, at most once per cadence, and keeps its own timer. `Reads::None` and `Reads::Undeclarable(reason)` register no wake. |
| Another task | `Command::EmitTo` puts an event on another task's stream. The routes are fixed in `tasks/a/kit.rs`: `call.wanted` goes to `sentinel-call`, `work.submitted` and `queue.step.cut_wanted` to both batchers, `queue.step.publish_wanted` to `publish`, `batch.settle_wanted` to `queue.step`. |
| A unit ending | `unit.ran`, submitted by the units source, for a unit the task started. A row that declares a unit instead hears `unit/<name>/ran`, retained and published by `unit-run`, so an end made while the scheduler was stopped reaches it at start. |
| A topic | A message on a topic the row's `topics` select, and each retained value at every subscribe. A message that arrives while an effect of the task is in flight runs it once the effect ends. |
| A ref move | `ref/<repo>/<refname>`, published by the component that moved the ref. No row watches a ref file, so a move nothing publishes runs nothing: a builder's own commits, a branch made or deleted outside the movers, and a fetch made by `dwarf`, `skew` or the `hel` command. The fetches, pushes and rebases of the queue, the runtime, `landing-pass` and `rebase-stale <bead>` publish what they move. A row names `LAND_REF_TOPICS` or `PUBLISH_REF_TOPICS`, spelled out per registered repository when it is built, or a static `ref/` filter. |
| A world stamp or stop | `world/state` or `stop/#` in the row's `topics`. A write to the stamp, scoped-stop, hold or capacity-pause files wakes no row; the row still reads them. |
| A gate yield, no-verdict, queue throttle or lapsed claim | `gate/+/yield/record`, `gate/+/+/noverdict`, `throttle/queue` or `claim/+/lapsed` in the row's `topics`. A write to `gate-yield/`, `noverdict/`, `queue-throttled` or `lapsed/` wakes no row. |
| A source | `mail.arrived`, `margin.changed`, `wake.sweep_found` and the other source events. |

No task is run on demand by name. The control socket can submit an event to a stream, which is how tests
and operator tools tick one.

### Modes, planes and classes

`SPIRA_TASK_MODES` is a list of `name=observe|act` entries read once at boot (`modes.rs`). Every registered
task must be named and every name must be a registered task; there is no default. In `observe` mode a
task's probes run and each effect is journaled as `effect.shadowed` without running. In `act` mode both
run.

A halt of the scheduler holds effects on the `Work` plane and lets effects on the `Signal` plane run, so a
stopped world can still page the operator. A row is `Signal` as a whole (`incident.probe`, `mail.wake`) or
lists individual effects in `signal`. `watch.publish` is on the signal plane for every task. The table
`tasks::SIGNAL_SAFE` names every signal effect with what its runner touches, and a unit verb may never be
one.

Each effect name runs under an effector class (`classes.rs`): `Store`, `Unit`, `Git`, `Forge`, `Host`,
`Container` or `Broker`. Each class has its own permit pool, so a slow class cannot take another's
permits. An effect with no class row is refused by a test rather than defaulted.

Several effects are shared rather than owned by one row (`tasks::SHARED`): `watch.publish`, which holds a
task's standing conditions on a retained broker topic `watch/<row>/<subject>`, and the unit verbs
`unit.start`, `unit.stop`, `unit.restart`, `unit.facts` and `unit.start_installed`.

### How tasks fail, in general

These rules apply to every entry below. The per-task column only adds what is specific.

- A handler that is not subscribed to `effect.failed` or `effect.timed_out` does not hear the failure. Its
  next tick observes the world again and decides afresh. This is the common case for the simple watchers.
- A handler that is subscribed gets the outcome as input to `decide`. An effect that was in flight at a
  restart is reported as lost, which is neither success nor failure; tasks that care name what they do
  with it.
- No task repeats a timed-out act without observing first (a test in `tasks.rs` drives every row under
  timeouts to hold this).
- A `decide` that returns a refusal writes nothing. The reason is set as a field `<task>.refused` on the
  wide event of that dispatch.
- A handler that panics has its stream quarantined; the other streams continue.
- A configuration key that does not resolve refuses the boot of the whole process, naming the task.

## The letter groups

The rows are split into one slice per family so that each family's rows live in their own file under
`tasks/`. The module comments give each letter a meaning; the letters carry no behaviour.

| Slice | Module comment | Shared kit |
|---|---|---|
| `CORE` | The service's own tasks: the heartbeat and the watchers under `watchers/` | `watchers/mod.rs` |
| `a` | Loop core: dispatch, gating, rounds, landing | `tasks/a/kit.rs` |
| `b` | Reconcilers and alarms | `tasks::b::kit` |
| `c` | Sweeps | `tasks::b::kit` |
| `d` | Watcher and alarm timers | `tasks/d/pattern.rs` |
| `e` | Further watchers, written in the shapes of family `d` | `tasks/d/pattern.rs` |
| `f` | Fleet and intake | helpers in `tasks/f.rs` |
| `g` | Sources and the cockpit collector | helpers in `tasks/f.rs`, `tasks::g::cockpit` |

The catalogue below is ordered by purpose, not by letter. The letter is given with each name so the module
can be found: `tasks/<letter>/<name with dots and hyphens as underscores>.rs`, or `watchers/<name>.rs` for
`CORE`.

In the tables, "cadence" without a number means the interval comes from the named configuration key.
"Probe" means the read is not journaled.

## Sources

Sources are not rows. Each is a `runtime::sources::Source` that the host registers
(`spira-runtime/src/sources/mod.rs`) and that submits events from outside the engine. None runs under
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

| Task | Trigger | Reads | Writes or publishes | Library | On failure |
|---|---|---|---|---|---|
| `intake.gh` (f) | Wakes on an issue delivery (`forge.changed`) and on `planning/` and `lifecycle/`; no period. Dues it arms: the rate-limit reset, the 3 h deferral alarm, a failed or refused filing or read, a carried-open number no answer settled | Open issues of each registered repository through the forge; the content store for existing references; the world halt | Work beads for trusted issues, untrusted records for the rest, a seen note, the close of a promoted untrusted record, an operator digest mail, an operator mail for an unverifiable author; retained topic `issue/<repo>/<n>` per issue transition; conditions on `watch/intake.gh/<repo>` and `/all` | `gh-intake` | A halted world decides nothing. A refused or failed filing is held as a condition from the next pass until the store shows the reference or the issue closes; a content-door refusal does not fail the effect. A repository with no `existing-issues` choice is held as a condition and not read. A run with no forge token fails the probe. A lost publish is asked again. |
| `intake.gh_closeout` (f) | Cadence `SPIRA_RUNTIME_GH_CLOSEOUT_SECS`; early wake on `gh-closeout/` | Count of pending closeout rows in the store | Comments on, and closes, the issue of each bead recorded as landed, superseded or dropped; removes the row | `gh-intake` | A failed forge call leaves the row for the next tick. None pending, or a halted world, ends the tick. |
| `intake.filings` (f) | Cadence `SPIRA_RUNTIME_INTAKE_FILINGS_SECS`; early wake on `lifecycle/` | Each host in `SPIRA_FILINGS_HOSTS` over a remote shell: the files in its outbox | A builder bead per filing, or an appended section on an open one; then moves the file to the host's acknowledged directory; alarm condition on `watch/intake.filings/<host>` | `filings-collect` | The order file, record, acknowledge, forget makes each step repeatable. A filing that keeps failing to parse alarms once per file. With no host configured every tick is a no-op. |
| `intake.kit_bump` (f) | Cadence `SPIRA_RUNTIME_INTAKE_KIT_BUMP_SECS`; early wake on `lifecycle/` | The crate registry named by `SPIRA_KIT_REGISTRY` over HTTP; the carried bumps per site | A bump bead per site for a new release, or an amended target on an open one | `kit-bump` | Per-site failures are a wide-event field only. A version that is not semver fails the probe. An empty registry key makes every tick a no-op. |
| `duties` (f) | A change under `lifecycle/` or `duties/`, delivered with the keys that moved; one timer for the nearest deadline among the open duties; the boot run and a run delivered no key read every WAITING `item-state` duty once | Only the duties the moved item or duty concerns, and the item's lifecycle row; the deadlines for the timer | `mark-duty` through `spira-lc` (DUE when `item-state=<S>` holds, the overdue mark at the deadline), `duty/<owner>/<id>` retained with state, item, deadline and text and cleared when the duty is DONE or WITHDRAWN, one operator mail per overdue duty (`duties.mail`, its own effect, so a refused mail leaves the OVERDUE topic standing) | `spira-lc`, `mail` | A refused mark (the duty moved first) changes and publishes nothing. Each run records `duties.evaluated` and `duties.pairs`. |
| `incident.file` (f) | Store change under `incidents/` only (no polling); a retry time it reports with `Due`; boot | Unfiled incident rows from the in-process store view | Files up to `SPIRA_INCIDENT_DRAIN_BATCH` incidents as beads per pass | `incident` | A look or a pass the store did not answer is tried again after one minute. A halt holds the run until resume. |
| `trigger.groom` (f) | Cadence `SPIRA_RUNTIME_TRIGGER_GROOM_SECS`; `persona/groom/pass` | The store: open trigger beads and the graph-hygiene score; the world halt; when the last finished pass ended, from the topic and carried | One groomer bead with its lifecycle row | `groomer`, `mimir-trigger` | Carries only the last finished pass. Files only when no trigger is open, the lane is admitted, and the score (READY, WORKING and REWORK rows plus landings since the last groom pass) reaches `SPIRA_GROOM_THRESHOLD`. The effect re-counts open triggers and refuses when one exists. A failed count is a skip; the next tick retries. |
| `trigger.warden` (f) | Cadence `SPIRA_RUNTIME_TRIGGER_WARDEN_SECS` | The store: open warden sweeps; the world halt | One warden sweep bead with its lifecycle row | `mimir-trigger` | As `trigger.groom`. |
| `trigger.mimir` (f) | Cadence `SPIRA_RUNTIME_TRIGGER_MIMIR_SECS`; early wake on `planning/`; `persona/mimir/pass` | The store: elapsed time, landings and invalid-closed rows since the last retrospective | One retrospective bead for the Mimir rune with its lifecycle row | `mimir-trigger` | As `trigger.groom`, with its own rule: files when the time since the last pass reaches `SPIRA_MIMIR_MAX_GAP_SECONDS`, or landings since then reach `SPIRA_MIMIR_LANDING_INTERVAL`, or any invalid-closed row exists. |
| `cr-cadence` (CORE) | Cadence `SPIRA_RUNTIME_CR_CADENCE_SECS` | The scheduled code reviews and the epoch the next is due | Stages the next review the morning after the last closes; conditions on `watch/cr-cadence/cr-<n>` (stale review) and `/all` (opening failed); an event on `/event` when one is staged | `cr` | A failed open is held as a condition and retried on a later tick. |

## Dispatch of dwarves

These tasks decide which rune gets a session and start it. See [dwarves-and-work.md](dwarves-and-work.md).

| Task | Trigger | Reads | Writes or publishes | Library | On failure |
|---|---|---|---|---|---|
| `sentinel-call` (a) | 60 s; early wake on `lifecycle/`, `readiness/`, `planning/`; `call.wanted` from `sentinel-pass` and the reconciler; `unit.ran` of a dwarf it started; `throttle/queue` | World halt and drain, release skew, capacity pause, live dwarves per rune from the unit manager, ready work per rune from the claim view, urgent and express work, the queue throttle stamp | Starts one transient unit per call (`sentinel-call.unit_start`); may stop the youngest reactive dwarf to free a slot for express work (`preempt`, logged by `preempt_log`); a metric per call | `sentinel` (its pure plan) | A failed ready read is unknown, never zero, so no call is made on it. A failed start is not counted as a live slot. A started unit is carried in flight until its `unit.ran` or until the observe no longer lists it. A gate that refuses (halt, skew, capacity, ceiling) is noted only when the reason changes. |
| `sentinel-pass` (a) | 120 s; early wake on `lifecycle/`, `readiness/`, `planning/`, `deliveries/`; `unit.ran` of the landing or reflect unit it started | Content rows, lifecycle rows, ready counts, live units, holder liveness, landing status, strand classification, skew, and twelve watchtower detectors, all in one probe | Lifecycle events (holder dead, wait holds, ask withdrawn), holds and unholds, reclaim facts, closes of landed red trackers, labels and notes, stop of a dead-lease holder, a stop request for doomed stacked work, the landing unit (`sentinel-pass.landing_start` starts `landing-pass land`, the gated landing pass that screens handed-on branches and requests their gates, as one transient unit; refused while that unit is active or activating), the reflect unit, an ask to the Concierge, a `queue.starved` incident event, a phase metric; emits `call.wanted` | `sentinel`, `dwarf` | Store writes are compare-and-set on the row version; a mismatch is a normal race and the next pass re-reads. `sentinel-pass.recompute_blocked` always fails, naming the store verb that does not exist. An unreadable row list makes no lifecycle decision that pass. An ask is refused while an open ask carries the same subject. |
| `persona.ops` (f) | Cadence `SPIRA_RUNTIME_PERSONA_OPS_SECS`, re-armed when a pass completes; `unit.ran` of its session; its own deadline timer; `persona/ops/pass` | The wanted sweep and its prompt from `persona/ops/pass` (each message, carried), the pause state, the world halt, the ops rune | Installs alert intake, writes the session brief, starts the ops session as a transient unit, stops it at the deadline, appends the ledger, prunes old sweep logs; condition on `watch/persona.ops/all` while the harness is red | `dwarf` (`ops_sweep`), `release` | A tick in any state but idle is refused naming the state. A unit that never reports its end leaves the machine running, then stopping at the deadline. No wanted sweep, a halt or a missing rune ends the tick silently. |
| `broker.exec` (d) | Store change under `work-requests/` or `work-request-index/` only; the time a running request goes stale | Queued and running work requests | Takes a request, runs `spira-lc work-exec <id>` as a child under a time bound, and finishes the request | `spira-store` | A runner that dies, is cut off at its bound or is lost to a restart leaves the request finished with exit 124 and the stage it reached. A request that is not queued is refused by the store, so it never runs twice. In observe mode requests stay queued. |
| `readiness-dependents` (CORE) | Store change under `lifecycle/` only; cadence `SPIRA_RUNTIME_READINESS_DEPENDENTS_SECS` as the minimum gap | Which records had an event since the carried store revision | Has the readiness of their dependents judged again; moves the carried revision | `spira-store` (through `World`) | The revision moves only after the judging succeeded, so a failed pass is asked again. |
| `claim-count` (CORE) | Store change under `lifecycle/`, `readiness/` only | Live rows at or past their fourth builder claim, with how each earlier session ended | Condition on `watch/claim-count/<id>` | none (store read) | Reports only; a failed read is not heard and the next wake reads again. |
| `supersede-duty` (CORE) | Store change under `lifecycle/`, `readiness/` only | Every manual hold that is a supersede request, with its successor's state | Supersedes the bead when the successor landed, lifts the hold otherwise (`supersede-duty.act`); condition on `watch/supersede-duty/<id>` | none (store through `World`) | The outcome of each act comes back to the handler and is reported; a failed act leaves the request standing. |
| `skuld-drafts` | Store change under `lifecycle/`, `planning/` only | Each bead with an event since the carried revision, and each request already held: lifecycle state, then title, priority, labels and draft dispositions | Condition on `watch/skuld-drafts/<request>` while the request is DONE with a draft neither filed nor declined (`skuld-drafts.observe`); the line says when drafts await a steward verdict, and OVERDUE once `SPIRA_STEWARD_DEADLINE_SECS` has passed since they were ready | none (store through `World`) | The first pass takes the head as its baseline; a request that cannot be read keeps its condition. |
| `steward-change` | Store change under `lifecycle/`, `planning/` only | Every SUBMITTED, CERTIFIED and IN_DELIVERY row the brief at its tip selects, and each landed item among what changed or is still owed: steward facts, title, priority, repo | Files a steward pass per selected tip (`steward-change.act`); condition on `watch/steward-change/<item>` once `SPIRA_STEWARD_DEADLINE_SECS` passes with no verdict; records each selected landing with whether it had captures | `git` for the brief and the diff | An express or hand-landed item is passed after LANDED and never held; the landing paths, not this task, keep a tip out. |

## Gating

These tasks screen submitted work and run the per-branch gate. See [gates-and-tests.md](gates-and-tests.md).

| Task | Trigger | Reads | Writes or publishes | Library | On failure |
|---|---|---|---|---|---|
| `sift` (a) | 60 s; early wake on `lifecycle/`, `planning/`, `batches/` | Per repository whose land mode is `queue` or `queue.local`: submitted and certified rows, the open round, branch tips, and per candidate the merge result, patch id, stack and identity diff from git | Fetches the base; writes an evidence note then a send-back (`GateRed`), a recorded pass (`Sifted`), or a supersede of a duplicate; emits `work.submitted` to the batchers for each passed bead | `sift` | A failed fetch refuses that repository's pass. A send-back waits until its note landed; a failed note holds the bead instead. Send-backs are capped at three per bead; a conflict is never counted. Store writes are compare-and-set, so a moved bead fails harmlessly. |
| `gate.worker` (a) | 30 s; `gate/#` jobs; `unit.ran` of a gate unit it started | The local gate queue and the admission slots | Claims a job, starts the gate as a transient unit, keeps the newest output files, files the verdict (`complete`), discards a job it should not hold, recovers a slot after a restart | `gate-worker`, `landing-pass` | Each slot is single-flight. A job already claimed is refused. A slot whose leg was lost is recovered by `gate.worker.recover`. |
| `watch.pass_rate` (e) | 900 s | The gate-timing ledger over a trailing window | A mail to the Concierge when the failure rate crosses the limit, in either direction (signal plane) | none (file read), `mail` | A missing ledger reads as healthy. An unchanged state sends nothing. |

## Rounds and landing

These tasks cut rounds, certify them, land the result and publish it to the forge. See
[rounds-and-landing.md](rounds-and-landing.md).

| Task | Trigger | Reads | Writes or publishes | Library | On failure |
|---|---|---|---|---|---|
| `batcher.local` (a) | 30 s; early wake on `lifecycle/`, `planning/`, `batches/` and `gate/#` jobs; `work.submitted` from `sift`; `queue.step.cut_wanted`; `unit.ran` of its legs | Per `queue.local` repository: the certified pool, open rounds, the pause state, leg units | Fetch and assemble of the round tree, the round record, the test-selection corpus leg, staging, certify and image-build legs as units, per-bead certify events, the landing, ejects of red members, withdraw of moved beads, rebase of stale branches, promote or abandon of a round, re-drive of an orphan, incident filings, close of superseded red beads, pause with its ask and alarm; emits `queue.step.publish_wanted` after a landing | `batcher-cut`, `batcher`, `queue`, `round-vm` | Single-flight per repository. Each write refuses on a state mismatch (a member not in the round, a bead no longer certified). A leg lost with its unit is re-driven once per orphan, then filed. A failed pause alarm, pause clear or landed-registry clear is tried again on the next tick. A failed close of superseded reds never blocks the landing. |
| `batcher.forge` (a) | 30 s; early wake on the same prefixes; `work.submitted`; `queue.step.cut_wanted`; `unit.ran` of its legs | Per `queue` repository: the pool and the open batch | Arms the forge merge queue, assembles the batch, runs the corpus leg, opens the batch pull request, captures screenshots, writes the verdict record, notes left-out beads, files incidents; emits `batch.settle_wanted` | `batcher-cut`, `batcher` | Opening refuses a moved member, foreign commits or a batch already open. Screenshots are best effort. A disabled repository or an open batch being settled leaves only the probe. |
| `queue.step` (a) | 120 s; early wake on `batches/`, `lifecycle/`; `batch.settle_wanted`; `unit.ran` of its judgement leg | Per `queue` and `queue.local` repository: the open batch, its pull request and check status from the forge, the standing publish record | Lands a green batch, closes its beads, pushes, closes or reruns pull requests, cancels runs, ejects a red member, runs the judgement leg as a unit, files a fix-forward bug, notifies by mail, writes queue records; publishes the retained topic `pr/<repo>/<n>` for a batch pull request right after reading it (opened, failed with the failing checks, green, merged, closed; only on a change); emits `queue.step.cut_wanted` and `queue.step.publish_wanted` | `queue`, `forge` | A busy repository is skipped, not failed. The land is compare-and-set on the batch state. A run is rerun at most once. A batch the Concierge claimed is left alone. |
| `publish` (a) | 1800 s; early wake on `batches/`, `lifecycle/`; `queue.step.publish_wanted` | Per `queue.local` repository that publishes: the publish record, the forge branch, the pull request and its checks | Pushes the publish branch, opens the publish pull request, starts or reruns CI, settles a green one by pushing the forge branch, closes or retires a stale one, cancels runs, writes the record, notifies by mail; publishes the retained topic `pr/<repo>/<n>` for a publish pull request right after reading it | `queue`, `forge` | A busy queue lock, a pull request that is not open, or checks that are not green make the settle wait for the next tick. A non-fast-forward push refuses. A rerun is tried once. |
| `landing` (a) | No period; woken by `lifecycle/`, `planning/`, `spira/` branch files and a `pull_request` delivery (`deliveries/`, `readiness/` and `locks/lifecycle/` are looks and wake nothing); 90 s minimum gap and retry after a failed effect | Per repository whose land mode is `pr` (this task is `landing-pass --pass`; the gated landing pass of the other modes, `landing-pass land`, is started by `sentinel-pass`): `spira/*` branches whose bead is handed on, and each pull request's state | Rebases, confines and force-pushes the branch; opens the pull request and enables auto-merge; records merged, closed or content-on-base deliveries; reopens, notes, requeues; asks the Concierge when a rebase is refused or loops | `landing-pass`, `forge`, `hel` | A delivery whose change is not in force on the base is an effect error. A force push refuses on a lease mismatch. A rebase refuses under a live holder. An ask is refused while one with the same subject is open. |
| `roundvm.section` (c) | 300 s, first tick 60 s after boot | Certification pass rows, the pool state file, the store | The `VmPool/pool` section in the store, only when the reading changed or the last publish is older than half the section's maximum age | `round-vm` | A failed publish is asked again on the next tick that measures a difference. |
| `deploy.verdict` (CORE) | No period: `forge.changed` push and check deliveries, and the give-up time it arms per queued commit | Deploy state after each forge tip move, and the home repository's newest daily acceptance run | A note to the operator for a failed or not-live deploy (signal plane); condition on `watch/deploy-verdict/<repo>` until a later deploy succeeds | none (`World` and `forge`) | Gives up on a deploy verdict after `SPIRA_PR_DEPLOY_GIVEUP`. A successful deploy is a topic only, never mail. |
| `publish-backlog` (CORE) | Cadence `SPIRA_RUNTIME_PUBLISH_BACKLOG_SECS`, plus a recheck timer | Per `queue.local` repository: commits the forge has not seen and the age of the first | Condition on `watch/publish-backlog/<repo>` while over the count or age limit, or while it cannot measure | none (git through `World`) | A tick that cannot measure says so once. Only a crossing is announced. |
| `overrides` (CORE) | Boot; the land leg's end on `unit/<name>/ran`; cadence `SPIRA_RUNTIME_OVERRIDES_SECS` as a backstop | The declared override files under `SPIRA_OVERRIDES` | Runs the overrides apply pass, which holds each unlanded override in place and retires those whose bead landed; condition on `watch/overrides/all` while it fails | none (child script through `World`) | With no override declared the pass starts nothing. A failure is held as a condition until a pass succeeds. |
| `watch.mend` (d) | 120 s; early wake on `mendings/`, `history/` | Mendings past their deadline, beads mended more than twice in a day, scoped stops whose bead condition is met | Appends alarm lines to the mend-watch log; lifts a scoped stop whose condition is met | `spira-store` | A breach already in the carry is not written again. A stop with a free-text or unparsable condition is kept, with the reason logged. |

## Detection and repair

These tasks watch the harness itself, raise conditions and alarms, and apply bounded remedies. See
[detection-and-repair.md](detection-and-repair.md).

### Reconcilers

| Task | Trigger | Reads | Writes or publishes | Library | On failure |
|---|---|---|---|---|---|
| `reconciler` (CORE) | a pass runs on a change a row declares; a backstop pass (`Duty::Backstop`) when no pass of any cause has run for `SPIRA_RUNTIME_RECONCILER_BACKSTOP_SECS`, which finds what a lost event hid, free disk and untagged images included; wakes on `lifecycle/`, `readiness/`, `batches/`, `planning/`, `gates/`; a `forge.changed` job delivery, whose queued kind arms a deadline `SPIRA_STRANDED_RUNNER_MIN_AGE` later and whose started or completed kind disarms it | The rows' own observations | Each row's step; emits `call.wanted` for the reconciler rune | `reconciler`, `reconciler-engine` | What the pass remembers, the armed deadlines included, is journaled only when it changes. The stranded-run check reads the forge only for a repository whose deadline has fallen due; a pass caused by anything else reads nothing for it. |
| `reconciler` (CORE), the row engine it hosts | A change under a prefix, file or forge kind a registered row declares, the end of a unit a row reads, and the task's backstop period, which runs every row | The row engine's record under `reconciler/rows/`, through `spira-lc` | A row's own step, and an incident for a gap its steps do not close | `reconciler_engine::table` | The pass fails and the next wake retries it; the record is read again at the next start |
| `hold-sweep` (CORE) | A change under `lifecycle/`, `readiness/`, `planning/`, a `spira/` branch ref or a diagnosing agent's verdict file (`locks/lifecycle/`, `history/`, `deliveries/` and `asks/` are looks and wake nothing) | The holds, their mailboxes and the diagnosis verdicts | Lifts, nudges and files for held beads through `spira-lc`; the sweep's events and log; the last-run record `hold-sweep.json` | `reconciler`, `reconciler-engine` | A sweep that cannot read its inputs records that and acts on nothing. |
| `suspension-reminders` (CORE) | A change under `lifecycle/` or to the control file `SPIRA_CTRL` (`deliveries/`, `readiness/` and `locks/lifecycle/` are looks and wake nothing) | Suspensions whose `until` date has passed or whose owner has landed | One reminder mail per suspension; the book of reminders sent | `reconciler` | A reminder whose mail fails or is lost is unsent and goes again at the next wake. |
| `flow.watch` (CORE) | No period. Wakes on `lifecycle/`, `planning/`, the bead-stage checkpoint, the `slots` samples and `world/state`; arms a deadline for a grace ending and for the instant a reading next changes by time alone. Looks are at least `SPIRA_RUNTIME_RECONCILER_BACKSTOP_SECS` apart, but for a grace ending | Flow series: backlog trend, stage velocity and dwell, round health, idle capacity, sentinel overrun, rework rate | A `reconciler-status` row per verdict; one mail to the Concierge per confirmed gap | `reconciler-flow`, `reconciler-engine` | A look that fails is taken again one look gap later. A metrics-store outage or a long sentinel pass on an otherwise quiet system is seen at the next wake. Kinds in `SPIRA_RECONCILER_SHADOW_KINDS` are judged but not mailed. |
| `lifecycle.section` (b) | Cadence `SPIRA_RUNTIME_LIFECYCLE_SECTION_SECS`; early wake on `lifecycle/` | Nothing itself: the store decides | Asks the store to publish its `lifecycle` section (a probe, since the store gates the write itself) | `spira-store` | The store answers `published: false` when its own floor has not elapsed. The section goes stale after its maximum age if the task stops. |
| `content.close` (b) | Cadence `SPIRA_RUNTIME_CONTENT_CLOSE_SECS`; early wake on `lifecycle/`, `planning/` | Lifecycle rows that are terminal while their content bead is open, from a cursor | A skew check, then one content close per bead | `spira-store` | A failed skew check holds the batch. One close per bead, so one failure does not hold back the rest. A close that was held, failed or was lost at a restart is named by the scan of the next moved head. No pass reads the whole store; that sweep is the operator's `spira-lc reconcile-content --apply`. |
| `heimdall.watch` (b) | Cadence `SPIRA_RUNTIME_HEIMDALL_WATCH_SECS` | Scheduler status over the control socket, store conditions, the bead mirror's age in the wiki checkout, one connect to the broker | Raises, refreshes and clears `heimdall`-owned conditions in the store; retained `alarm/<key>` topics on the broker; a fallback alerts file under `<run>` while the store is unreachable; a `broker-down` condition and one operator mail per broker outage | `heimdall` | A condition list that times out means saturated, not unreachable: due raises are held for the next pass. With the store unreachable it still sends alarm topics and carries the raise. |

### Incidents and alarms

| Task | Trigger | Reads | Writes or publishes | Library | On failure |
|---|---|---|---|---|---|
| `incident.alarms` (b) | No period. Changes under `telemetry/sections/` and to the alarm attempt record, and the Alarms section's target latency; woken runs are at least `SPIRA_RUNTIME_INCIDENT_ALARMS_SECS` apart | The store's section snapshot and the alarm attempt record | Pages the operator by mail with a maildir fallback, asks the floor question (all signal plane); appends the attempt record; publishes its status section | `incident`, `reconciler-engine`, `mail` | The page runner records its own attempt, so a page and its record cannot diverge. A floor ask lost at a restart is asked again; any other lost effect changes nothing. A failed observe or publish is asked again `SPIRA_RUNTIME_INCIDENT_ALARMS_SECS` later. An invalid mailbox refuses. |
| `incident.settle` (b) | Cadence `SPIRA_RUNTIME_INCIDENT_SETTLE_SECS`; early wake on `lifecycle/`, `planning/` | Open incidents and whether the fix each waits on has landed and is in the active release | Closes the incident with evidence, or writes a note then a label, and appends the incident log | `incident` | The label follows only a successful note, so a failed note is retried whole. A close or note lost at a restart returns the incident to open; the note may then be written twice. |
| `incident.probe` (e) | 3600 s; whole row on the signal plane | The newest probe attempt under `<run>` | One probe mail through the primary delivery path to the `alarms-probe` mailbox | `incident`, `mail` | It refuses the fallback path by design, so a broken primary shows as a failed probe. |
| `heartbeat` (CORE) | Cadence `SPIRA_RUNTIME_HEARTBEAT_SECS` | Nothing | An HTTP ping of `SPIRA_RUNTIME_HEARTBEAT_URL` | `runtime` | With no URL the ping answers "no heartbeat url configured" and succeeds. |
| `inbox.notify` (e) | 300 s | Every watcher log row and its read cursor, each row's health assertion, unit states, mail health | An operator alert when events reached no reader or a watcher stopped producing (signal plane); a standard-procedure match, its tool as a transient unit, the applied record, and a note to the Concierge (signal plane) | `watchd`, `sop` | A refused send leaves the stamp unset, so the next pass asks again. The same procedure is not run a third time for one row. A mail-health read that cannot check fails the probe. |

### Standing conditions on beads and asks

| Task | Trigger | Reads | Writes or publishes | Library | On failure |
|---|---|---|---|---|---|
| `bead-sweep` (CORE) | Cadence `SPIRA_RUNTIME_BEAD_SWEEP_SECS`; early wake on `lifecycle/`, `readiness/`, `planning/` | One snapshot classifying every live bead as OK, BLOCKED, HELD, ASK or SUSPECT | Repairs an open bead that has no lifecycle row; conditions on `watch/bead-sweep/<id>` | `sentinel`, `bead` | Failures are not heard, except a timeout; the next tick reads again. |
| `asks` (CORE) | Cadence `SPIRA_RUNTIME_SWEEP_SECS`; early wake on `planning/`, `lifecycle/` | Open asks, and for each a fact that already settles it (its work bead is over, or a design it names is approved) | Condition on `watch/asks/<ask>-<hash>`; closes nothing | none | Reports only. Pairs past the store row's bound are counted, not named. |
| `asks.verify` (b) | Cadence `SPIRA_RUNTIME_ASKS_VERIFY_SECS`; early wake on `planning/`, `lifecycle/` | Open asks carrying a verify command; epics wrongly carrying the ask label | Runs each command as a child shell under `SPIRA_VERIFY_TIMEOUT`; on success closes the ask and withdraws it from its work bead; condition on `watch/asks.verify/<id>` for a mislabelled epic | `spira-store`, `mail` | A command that fails or times out leaves the ask open. An already closed ask or a terminal work bead is a quiet no-op. |
| `asks.moot` (c) | Cadence `SPIRA_RUNTIME_ASKS_MOOT_SECS`; early wake on `planning/`; `lifecycle/` is a look (the acts' `show` and `withdraw-ask`) and wakes nothing | Open asks carrying a `MOOT-WHEN:` predicate | Runs each predicate as a child shell under `SPIRA_MOOT_TIMEOUT`; on exit 0 resolves the ask and withdraws it from each work bead | `cockpit-ops`, `spira-store` | Exit 124 is a timeout and any other exit means still live; neither writes. An id that is a work bead is refused. |
| `design-asks` (CORE) | Cadence `SPIRA_RUNTIME_DESIGN_ASKS_SECS`; early wake on `planning/`, `lifecycle/` | Design pages in draft or review, and the text of every open ask | Condition on `watch/design-asks/all` while a page has no ask or the pages cannot be listed | none | Being unable to list the pages is itself the condition. |
| `brain-dirty` (CORE) | Cadence `SPIRA_RUNTIME_BRAIN_DIRTY_SECS` | Uncommitted paths in the wiki checkout with their modification times | Condition on `watch/brain-dirty/all` while a path is older than `SPIRA_BRAIN_DIRTY_AGE` | none (git through `World`) | A failed read is heard and the condition is left as it was. |
| `writer-grants` (CORE) | `serve/spira-lc`, the release's activation lock, `serve/writer-grants`; at most once per `SPIRA_RUNTIME_WRITER_GRANTS_SECS` | The verdict the store server holds on the content writer's grants, and whether an activation is under way | Condition on `watch/writer-grants/all` while a grant is lacking or unreadable | none | Unreadable grants are the condition, except while an activation is under way. |
| `wake-audit` (CORE) | Cadence `SPIRA_RUNTIME_SWEEP_SECS`; `wake.sweep_found` from the engine | The engine's reports of runs that found work on the sweep alone, which means a wake was missed | An event on `watch/wake-audit/event`, once per cause per process: the store source lost a change, or a row's declared reads did not cover what it decides from | none | It has no effect of its own besides the publish. |

### Watches on the host and the pipeline

| Task | Trigger | Reads | Writes or publishes | Library | On failure |
|---|---|---|---|---|---|
| `watch.tower` (d) | 1800 s; `gate/#` jobs; gate yields, no-verdicts, `throttle/queue` and lapsed claims | The pipeline's vital signs in one long probe (deadline 330 s) | Says the sweep retained on `persona/ops/pass` (wanted with its prompt, or nominal), raises one deduplicated alarm per escalation on `alarm/<reference>`, clears ended ones, runs the drain check while draining, appends its log | `watchtower`, `incident` | A halted world says no sweep and raises nothing. An alarm whose cause the control plane suspends is refused. Only a positive reading clears an alarm. |
| `watch.throughput` (e) | 60 s; early wake on `lifecycle/`, `batches/` | Per repository: unheld beads waiting to land and since when, the last landing on the landing ref, round records, abandoned rounds, passing-versus-landed ratio | One express P0 incident per stall episode; removes round record files for rounds the store has ended; conditions on `watch/throughput/<repo>` and `/all`; a dependency wait as an event on `/event` | `incident`, `spira-world` | A count that cannot be read files nothing and is held as BLIND once it has lasted the stall bound. A store read that fails inside an activation's restart window says nothing. A record file naming a round the store holds open is refused clearing and held by name. |
| `watch.transitions` (e) | Cadence `SPIRA_TRANSITIONS_PERIOD`; `gate/#` jobs; `round/#`, whose `progress` is the delivery owner's heartbeat | Dwell per lifecycle state from the store, release activation records, owner heartbeats, pull request reads for `pr` repositories | One line in the transitions log when the table changed; `P0 STALL` and `P0 BLIND` conditions on `watch/transitions/<repo>` and `/all` | `release`, `spira-world`, `landing-pass` | A failed or timed-out observe is BLIND, never an all-clear. Inside an activation's store-restart window an unreadable store is a log line only. A pass that cannot read keeps what it held. |
| `watch.perf` (d) | 300 s | Latency of the store probes listed in the perf-probe file, with phases and top callers | Appends alarm lines to the perf-watch log and slow samples to the slow log, pushes a metric per probe, holds each alarm on `watch/perf-watch/<probe>` | `perf-watch`, `spira-otel` | A timed-out probe is itself an alarm. A lost metric push is a gap in the series, not a failure. A malformed probe file refuses at boot. |
| `watch.refusals` (d) | 3600 s | Refused lifecycle events over a trailing window, grouped into classes | Files one incident per class past its baseline, at most once per repeat window | `refusal-watch`, `incident` | A failed filing is heard and the class is deferred to the next tick. |
| `watch.runtime` (d) | 21600 s | Each repository's pinned Rust, Node and Python lines; upstream support tables over HTTP | Files a bump bead for an unsupported pin, pushes two metrics, appends a "cannot check" line to its log | `runtime-watch`, `spira-otel` | A source that cannot be checked is logged, never silent. A pin whose bump is already live is not filed again. |
| `watch.skew` (d) | 3600 s | The release in force against the landed base of each repository | An operator question when they differ and no hotfix is recorded; a log line when a refresh keeps being declined; a refresh (fetch, fast-forward, release build and activate) for checkout and release mode | `skew` | An unsourceable configuration fails the probe as could-not-check. A `queue.local` repository is check-only: the refresh is never asked. A condition already in the carry is not escalated again. |
| `watch.sop_lint` (d) | 3600 s | The standard-procedure shelf, linted; the world halt | Files one incident naming the lint findings | `sop`, `incident` | Stateless; the incident reference deduplicates. A halted world decides nothing. |
| `watch.off_box` (e) | a store revision, a ship-directory change or a deadline it armed | The control store's head revision, the newest shipped revision and its time, the last revlog drain's error, the oldest staged snapshot | Condition on `watch/off-box/all` while the shipped revision lags past its bound or the oldest snapshot is too old | `state-store-sqlite` | A failed observe makes and clears nothing. Blind for longer than `SPIRA_LC_SHIP_MAX_AGE_SECS` it says `CANNOT TELL` once. A missing shipped marker is an error, never revision 0. |
| `watch.backup_age` (e) | 900 s | Backup and restore-drill stamp files under `<run>` for each content database and the control store | A mail alert on a state change (signal plane) | `mail` | No destination or no database configured reads as nothing to watch. An unchanged state sends nothing. |
| `watch.store_unit` (e) | At boot, and when the unit's state is delivered; no interval | The bead store unit's state from the unit manager | One operator alert when the unit is neither active nor activating and one clear when it is back (signal plane); condition on `watch/store-unit/all` | `mail` | With `SPIRA_DOLT_DATA` empty no unit is installed and nothing is sent. |

## Cockpit and operator surfaces

These tasks keep the operator's panes, mail and session alive. See [cockpit.md](cockpit.md) and
[messaging-and-law.md](messaging-and-law.md).

| Task | Trigger | Reads | Writes or publishes | Library | On failure |
|---|---|---|---|---|---|
| `cockpit-tier-5s` (g) | Cadence `SPIRA_RUNTIME_COCKPIT_TIER_5S_SECS`; early wake on `lifecycle/`, `readiness/`, `batches/`, `planning/`, `conditions/`, `asks/`, `mendings/`, `landed/` | Probes `now`, `slots` and the fast view group, in process, each under its own timeout | The merged key-value snapshot, retained on `cockpit/snapshot`; every pass also keeps the ops document current | `cockpit-collect`, `cockpit-ops` | Only the instance named by `SPIRA_RUNTIME_COCKPIT_TIER_WRITE` may write; any other refuses. A probe that fails or times out is answered `stale` with its last good values when it has answered before in this process; when it never has, it is answered `error` or `timeout` with no values. A failed read is never 0. A failed publish drops the carried digest so the next pass publishes again. |
| `cockpit-tier-60s` (g) | Cadence `SPIRA_RUNTIME_COCKPIT_TIER_60S_SECS`; early wake on store prefixes including `edges/`, `stays/`, `telemetry/sections/` | Six probes: `inflight`, `well`, `repo_labels`, `strands`, `ratelim`, `goodput` | The same merged snapshot; one `slots` time-series row when a field changed | `cockpit-collect`, `cockpit-ops` | As the fast tier. A slots sample that cannot be written is logged and the pass continues. |
| `cockpit-tier-600s` (g) | Cadence `SPIRA_RUNTIME_COCKPIT_TIER_600S_SECS`; early wake on `lifecycle/`, `readiness/`, `batches/`, `planning/` | Five probes: `core_detail`, `dup_refs`, `unsent`, `czar_triggers`, `hel` | The same merged snapshot | `cockpit-collect` | As the fast tier. |
| `cockpit.ensure` (g) | No period. First tick 120 s after boot, then on a change to a file it watches or an end of its unit, looks at least 60 s apart | The tmux socket and a few files and settings that are the cockpit's inputs | Starts the installed cockpit-ensure unit on the first tick and when an input moved | `cockpit-ops` | The start is recorded when asked, so a failed run is not retried until an input moves. It never judges cockpit health itself. |
| `concierge.ensure` (g) | 600 s, first tick 60 s after boot | The Concierge session record, the process running in its directory, the session-hook settings file, the target of the release's `current` link, and whether the session reads its deliveries | Starts the installed Concierge unit when the session is gone or changed; one operator alert per episode in which the session is not reading (signal plane) | `spira-sub`, `release` | A start that failed is not repeated under an unchanged observation. Whether to start, resume or refuse stays with the unit's own script. |
| `mail.wake` (g) | `mail.arrived` for a mailbox with a wake command; its own due timer; a boot sweep at the slowest back-off step; whole row on the signal plane | Each registered mailbox's unread count and age | Runs the reader's operator-declared wake command through the process port, after a settle window (`SPIRA_MAIL_SETTLE` seconds, or `SPIRA_MAIL_SETTLE_EVENT` when the newest mail is a machine event) so a burst is one wake; a mailbox registered with an empty command is read and never woken; being on the signal plane, the wake runs through a halt | `mail` | Retries follow the `SPIRA_MAIL_WAKE_BACKOFF` steps. One retry chain per mailbox survives; the boot sweep resumes a chain a restart forgot. |
| `mail.answers` (b) | Cadence `SPIRA_RUNTIME_MAIL_ANSWERS_SECS`; `mail.arrived` | Replies in the reply window that are not yet marked complete, and unread mail | Notes the reply on the original and work beads, closes the ask, lifts the hold, records the answer, writes a refused or abandoned line to the Concierge maildir, appends its ledger, publishes mailbox state to the broker; an event on `watch/mail.answers/event` per refused step | `mail`, `bead` | Every store act marks its step on success and `fail:<step>` on failure, so a re-offered effect is a no-op. A typed store refusal is reported, not retried. A broker out of reach is logged and the values go out on reconnect. |
| `forge-hook` | `funnel.state` only, from `tailscaled`'s own notifications; no timer | Whether Tailscale Funnel forwards `/github` to the `forge.changed` listener, as the source judged it from `tailscaled`'s status and serve configuration | Condition on `watch/forge-hook/funnel` while Funnel is not forwarding; the Funnel-returned cause to `forge.changed` (`forge-hook.funnel-returned`), once per return | none (in-process) | Nothing reads Tailscale's state on an interval. A mapping edited without a `tailscaled` notification is heard at the next one or the next start; `spira-doctor` names a mapping that is absent or points elsewhere. The first state a start hears raises or clears but gives no cause: the listener reads the delivery log at its own start. |
| `topic-feed` | `topic.feed` only, from the `topic.changed` source; no timer | Whether the runtime is subscribed to the broker | Condition on `watch/topic-feed/broker` while it is not | none (in-process) | While the broker itself is down the publish is held and goes out, then clears, on its return. |
| `margin-comments` (CORE) | `margin.changed` and `margin.unreachable` from the source; an overdue timer; a boot sweep at `SPIRA_RUNTIME_SWEEP_SECS` | The review reader's change feed | Publishes each operator comment on the retained topic `review/<id>`; on a publish, runs the review unseal or says a design page published on `review/<id>`; condition on `watch/margin-comments/all` while an overdue feed is unreachable; an event on `/event` for a dropped act | `margin-client` | The boot timer sweeps failed acts for another try. |
| `submission-provision` (a) | Daily calendar, plus a tick 120 s after boot | The tailnet state, the certificate's remaining life, the submission settings, the firewall | Renews the certificate, sets empty submission settings, writes the password file, opens the firewall port, reloads the `submission` source; condition on `watch/submission-provision/all` | `spira-submission` | A certificate that needs the operator is a note, not an error. Only empty settings are set. The reload is asked only when something was set or renewed. |

## Housekeeping

These tasks reclaim disk, ship backups, prune history and keep mirrors current.

| Task | Trigger | Reads | Writes or publishes | Library | On failure |
|---|---|---|---|---|---|
| `hel.sweep` (c) | No period or calendar; woken by `lifecycle/`, `planning/`, `readiness/`, `deliveries/`, the files it reads and a `pull_request` delivery, and observes at boot | Per repository: `spira/*` branches, their rows, worktrees and pull request tips | Sends a finished branch onward, marks content already on the base, closes on land, archives a branch under `refs/archive/`, frees or orphans worktrees (with a tar salvage), prunes worktree metadata | `hel` | The pass has a 900 s budget in its carry; the remainder is resumed at once by the due the stopped pass arms. A send re-checks its witness mid-way. An archive whose read-back differs is refused. A tick with a pass in flight re-arms only. |
| `hel.reap_terminal` (c) | Calendar `SPIRA_RUNTIME_HEL_REAP_TERMINAL_CALENDAR` with jitter; one catch-up pass | Worktrees and scratch entries of beads whose row is terminal | Destroys the worktree, removes scratch, prunes once per repository that lost one | `hel` | Refuses a path outside the worktree root, a live holder or a working row. A symlink is unlinked, never followed. A halted world or a refused list leaves only the probe. |
| `hel.reap_stale` (c) | Cadence `SPIRA_RUNTIME_HEL_REAP_STALE_SECS` | Worktrees with no live holder, from the store and the holder records | Destroys each stale worktree; prunes only after a removal succeeded | `hel` | The same refusals as `hel.reap_terminal`. |
| `sweep.target` (a) | 120 s | Free disk under the worktree root, idle build-output directories, stale foreign-cache run directories, hand-built targets under `SPIRA_HAND_TARGET_ROOTS` | Removes idle build output oldest first while below the floor; removes stale foreign runs and idle hand-built targets every tick | `testenv` | Each removal re-checks at run time that the target is still idle and unheld. Failures are not heard; the next tick observes again. It runs while the world is halted. |
| `sweep.reclaim` (c) | Cadence `SPIRA_RUNTIME_SWEEP_RECLAIM_SECS` | The compile cache size, idle top-level temporary directories, the loose-object backlog of each repository and of the wiki checkout (`SPIRA_WIKI`, when set), log sizes | Trims the cache to its cap, removes idle temporary directories, runs git maintenance (loose objects and incremental repack), caps logs by copying the newest lines aside and truncating in place | `reclaim` | A maintenance lock younger than 1200 s is an error for that repository and never stops the others; an older one is removed. Lines a log cap drops are not recoverable; everything else is rebuildable. |
| `sweep.tsd` (c) | Calendar `SPIRA_RUNTIME_SWEEP_TSD_CALENDAR`; one catch-up pass | Each time-series family's oldest row against its retention | Prunes one family per effect, by rewriting the file under the appenders' lock | `tsd` | A family file replaced while pruning is left for the next pass. A row with an unreadable timestamp is kept. |
| `sweep.archive` (c) | Cadence `SPIRA_RUNTIME_SWEEP_ARCHIVE_SECS` | Session transcripts under the token-projects directory against their archive cursors | Stores each changed transcript compressed (a full copy, or appended frames), then appends the index | none (in module, `sha2`) | A missing or mismatching cursor, a shorter source or a rewritten body makes the pass a full copy. An unreadable source is skipped. Nothing ever deletes a body. |
| `mail.tidy` (c) | Cadence `SPIRA_RUNTIME_MAIL_TIDY_SECS`; early wake on `planning/` | The operator mailbox against the state of each message's ask | Moves settled messages into the mailbox's archive | `mail` | A rename of an already moved file is a no-op. A target outside the archive directory is refused. |
| `lc.ship` (c) | Cadence `SPIRA_LC_SHIP_SECS` | Counts of staged revlog runs, snapshots and snapshot sums in the control store's ship queue | Uploads each kind oldest first to `SPIRA_LC_BACKUP_URL`; writes `last-drain.json` after every pass | `state-store-sqlite` | A drain stops at the first refusal so the retry is the same object. Any outcome returns the kind to idle and a request past its deadline counts as idle, so a lost outcome cannot wedge it. With no destination nothing is asked. |
| `watch.dwarf_usage` (e) | Cadence `SPIRA_RUNTIME_DWARF_USAGE_SECS` | Each live dwarf unit's control-group counters and the size of its worktree and build directory | Pushes the sample to the metrics store | `spira-otel` | Measurement only. A refused push or a missing endpoint fails the probe and nothing else. |
| `watch.unit_usage` (e) | 60 s | The control-group counters of every unit of the harness user, per unit class | Pushes the sample to the metrics store | `spira-otel`, `runtime` | As `watch.dwarf_usage`. |

## Contracts with the other groups

- **Runtime** ([runtime.md](runtime.md)) provides the engine, the journal, the effect pools by class, the
  unit manager port, the calendar parser and the task rig the acceptance tests drive every row with.
- **Stores** ([stores.md](stores.md)) provide the lifecycle store's socket client, the `store.changed`
  feed and the in-process views that probes read through.
- **Configuration** ([configuration-and-releases.md](configuration-and-releases.md)) must register every
  key a row declares and must name every task in `SPIRA_TASK_MODES`; either gap refuses the boot.
- **The simulator** ([simulator.md](simulator.md)) must hold a double for every effect of every row; a test
  in `tasks.rs` compares the two tables.
- Each task's real work is in the library crate named in its row. The task module holds only the snapshot,
  the carry, `decide` and thin runners, and a static scan in the acceptance helpers refuses a task module
  that launches a process itself.
