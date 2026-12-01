# Glossary

One alphabetical list of the harness's terms. Each entry is one or two sentences and ends with the document
that explains the term. Where a word has more than one meaning, the senses are numbered. For the ideas in
reading order see [concepts](concepts.md); for how they fit on one machine see
[architecture](architecture.md).

- **Absent / wedged**: the watchdog's two unhealthy verdicts: the scheduler's unit is not running; it runs
  but turns have stopped. [watchdog](../watchdog/README.md)
- **Absolve**: the break-glass clearing of a red recorded against a tip that was wrongly blamed; it demands
  the checks run and the tip they ran on. [queue](../queue/README.md)
- **Acceptance**: installing a release on a clean machine and carrying one bead from call to landing with a
  stand-in agent; the verdict is `PASS`, `PARTIAL` or `FAIL`. [release](../release/README.md)
- **Acking reader**: the single attached reader of a subscriber whose acknowledgement marks a delivery as
  read. [spira-sub](../spira-sub/README.md)
- **Acknowledge**: (1) in intake, moving a filing from a product host's `outbox/` to `acked/` once its bead
  holds it; (2) in the panel, marking an alert seen without closing it.
  [intake](components/intake.md), [cockpit](components/cockpit.md)
- **Activation**: switching the machine to another release: stage configuration, render units, move
  `current`, restart what changed, or restore everything on failure.
  [configuration and releases](components/configuration-and-releases.md)
- **Activation history**: the stack of activations under `<run>/release/` that `release rollback` pops.
  [release](../release/README.md)
- **Actor**: (1) the identity an event names as its sender; (2) in the simulator, one pass of a periodic job
  on the event loop. [lifecycle](components/lifecycle.md), [simulator](components/simulator.md)
- **Admission slot**: one of `SPIRA_CERTIFY_PAR` host-wide permits to run a gate. [gate](../gate/README.md)
- **Alarm**: a retained topic `alarm/<key>` that stands while a condition is true and is cleared when it
  ends. [detection and repair](components/detection-and-repair.md)
- **Allow list (shrink-only)**: a per-rule record of existing violations that may lose entries and never
  gain them. [spira-lint](../spira-lint/README.md)
- **Applications ledger**: the append-only record of each time a runbook was applied and whether it held.
  [sop](../sop/README.md)
- **Ask**: a question or decision the harness is waiting on the operator for: a tracking bead, a mail with
  a stated default, and a record tied to the work bead it blocks.
  [messaging and law](components/messaging-and-law.md)
- **Ask hold**: the hold an ask places on its work bead; only a reply or closing the ask lifts it.
  [lifecycle](components/lifecycle.md)
- **Attempt / charge**: a session end recorded against a bead; a charged attempt counts toward poison.
  [spira-claim](../spira-claim/README.md)
- **Attribution**: finding which member of a round owns a red, by the paths the failure names, by compiler
  errors, or by rerunning without each suspect. [batcher](../batcher/README.md)
- **Attribution spool**: the directory through which `batcher-cut` requests reruns and `round-vm` answers.
  [batcher-cut](../batcher-cut/README.md)
- **Audit event / audit log**: the stored record of one control-store transaction under `events/<rev>`: who,
  what kind, on what evidence, which keys; refusals of lifecycle events are recorded too.
  [stores](components/stores.md)
- **Backend**: the storage trait a control-store engine implements; it applies a batch as head plus one or
  answers `Stale`. [state-store](../state-store/README.md)
- **Base fix**: a bead that repairs a red landing ref; it travels ahead of everything else.
  [rounds and landing](components/rounds-and-landing.md)
- **Base trial**: running the landing ref alone to tell whether a red belongs to the branch or to the base.
  [gate](../gate/README.md)
- **Batch**: the stored record of a round, at `batches/<repo>/<id>`, with its own state machine.
  [lifecycle](components/lifecycle.md)
- **Batch pull request**: the one pull request that is a `queue.forge` round. [queue](../queue/README.md)
- **Batcher**: (1) the library and scheduler tasks that cut, drive, attribute and land rounds; (2) the rune
  of the same name, which judges a red a round could not attribute.
  [rounds and landing](components/rounds-and-landing.md)
- **Bead**: a work item: title, body, labels, priority and dependencies, with one lifecycle row.
  [dwarves and work](components/dwarves-and-work.md)
- **`bead-stage`**: the observation family with one row per lifecycle transition, written only by the
  lifecycle exporter. [tsd-lifecycle-export](../tsd-lifecycle-export/README.md)
- **Boot tick**: a task's first event after the scheduler starts. [runtime](components/runtime.md)
- **Bound verb / lane verb**: a `work` verb that acts only on the session's own bead; a verb forwarded
  unbound and allowed per persona. [work](../work/README.md)
- **Break-glass**: the reason, evidence and evidence tip an operator supplies to override a lifecycle
  safeguard. [lifecycle](../lifecycle/README.md)
- **Brief**: the rendered system prompt and task given to a session; for the Concierge, its rune with
  placeholders filled plus the statute book in force. [dwarf](../dwarf/README.md), [cockpit](components/cockpit.md)
- **Broker**: (1) the message broker, `mosquitto` on a Unix socket, run by `spira-broker.service`; (2) the
  program `broker`, which holds forge credentials and answers only specific, logged requests; (3) the part
  of `spira-lc` that decides which `work` verbs a persona may run.
  [messaging and law](components/messaging-and-law.md), [broker](../broker/README.md)
- **Build spec**: the `## Build` section a builder bead must carry. [bead](../bead/README.md)
- **Bump bead**: the single open bead per site (`kit-bump`) or per repository and runtime (`runtime-bump`)
  that carries a version move. [intake](components/intake.md)
- **Bus**: the message broker and the topics on it. [messaging and law](components/messaging-and-law.md)
- **Cadence**: the interval or calendar expression between a task's ticks.
  [runtime tasks](components/runtime-tasks.md)
- **Call world**: a `driver = "calls"` scenario: the call decision played pass by pass.
  [simulator](components/simulator.md)
- **Cannot check**: in intake, an unreadable upstream document or pin; never treated as supported.
  [runtime-watch](../runtime-watch/README.md)
- **Cannot tell**: exit code 2: the store could not answer or the answer was lost. A read may be repeated,
  a write only under the same request id; it never means "no". [stores](components/stores.md)
- **Capacity pause**: the shared record that the agent account's usage window is spent, with its reset time.
  [dwarf](../dwarf/README.md)
- **Carry**: a task's state between ticks, read back from its own stream and emitted only when it changes.
  [runtime tasks](components/runtime-tasks.md)
- **Cascade**: one store transaction carrying several machine events and their audit entries (`cut`,
  `land`, `eject-member`, `abandon-batch`). [spira-lc](../spira-lc/README.md)
- **Catch-up**: (1) the one pass a calendar task fires at boot when a restart missed its slot; (2) the
  unit-run recorder's start-up pass over loaded units.
  [runtime tasks](components/runtime-tasks.md), [unit-run](../unit-run/README.md)
- **Cause**: the closed reason a round pass ended (`green`, `red-attributed`, `contention-flake`,
  `over-cap`, `vm-lost`, `infra`); it decides the pass verdict. [tsd](../tsd/README.md)
- **Certificate (tree certificate)**: the record, keyed by repository and tree, that a named source (a gate
  pass or a green round) certified one exact tree; required to land. [gate](../gate/README.md)
- **Certified**: a tip that passed its gate alone; the bead state `CERTIFIED`.
  [rounds and landing](components/rounds-and-landing.md)
- **Change class**: a kind of store change (content, rounds, records) mapped to the key prefixes that
  signal it. [store-view](../store-view/README.md)
- **Channel (plugin)**: the MCP server `spira-sub channel`, started by the agent client, that injects
  deliveries into a session. [spira-sub](../spira-sub/README.md)
- **Charge**: (1) see attempt; (2) CPU time and read calls billed to one effect across the threads that did
  the work. [ports](../ports/README.md)
- **Chatter**: the message class for an event that matters only when it happens; not retained.
  [spira-pub](../spira-pub/README.md)
- **Check / habit**: rows in a repository's `.spira/checks.toml` (run before a dwarf submits) and
  `.spira/habits.toml` (run on edited files or at session stop). [work](../work/README.md),
  [habits](../habits/README.md)
- **Checkpoint**: (1) the facts that let a session stopped by a world stop be resumed; (2) the lifecycle
  exporter's record of how far it has copied; (3) moving SQLite write-ahead-log contents into the main
  file. [dwarf](../dwarf/README.md), [state-store-sqlite](../state-store-sqlite/README.md)
- **Chokepoint**: `hel`'s single path for destroying a worktree or branch. [hel](../hel/README.md)
- **Claim**: the compare-and-set lifecycle event that gives one holder a bead under a lease.
  [dwarves and work](components/dwarves-and-work.md)
- **Claim lock**: the store lock taken with a claim; its creation revision is the fencing token and its
  expiry is the row's lease. [spira-lc](../spira-lc/README.md)
- **Clear**: removing a retained topic value by publishing an empty retained message.
  [spira-pub](../spira-pub/README.md)
- **Cockpit**: the terminal layout and tools the operator reads and types into. [cockpit](components/cockpit.md)
- **`cockpit.env`**: the merged `KEY='value'` snapshot of all collector tiers under `<run>`.
  [cockpit-collect](../cockpit-collect/README.md)
- **Command**: what a handler returns: an emitted event, an effect or probe request, a timer or a note.
  [runtime](../runtime/README.md)
- **Composition**: what a gate decides to run for a diff: unit, suites, or fences only; the gate mode can
  restrict it. [gate](../gate/README.md)
- **Concierge**: the operator's long-lived agent session, started with a composed brief in its own terminal
  server; it claims no beads. [cockpit](components/cockpit.md)
- **Condition**: (1) a standing finding a scheduler task holds on a retained topic `watch/<task>/<subject>`
  until it clears; (2) a record under `conditions/<owner>/<key>` in the control store.
  [runtime tasks](components/runtime-tasks.md), [heimdall](../heimdall/README.md)
- **Config delta**: the source tree's statement of which keys a commit adds, removes or renames
  (`spira/config-delta.toml` plus per-change fragments), applied at activation.
  [configuration and releases](components/configuration-and-releases.md)
- **Configuration spec**: the value of `SPIRA_TOML`: one `spira.toml`, or layers joined by `:` where later
  ones override. [spira-config](../spira-config/README.md)
- **Confinement**: the check that a branch touches only its own repository's files.
  [landing-pass](../landing-pass/README.md)
- **Containment**: the rule that a non-`prod` instance stays inside its workspaces directory and names no
  checkout with a network remote. [spira-config](../spira-config/README.md)
- **Content door**: the allow-listed reads and writes of the planning store that `spira-lc` performs; the
  only way bead content is read or written. [spira-lc](../spira-lc/README.md)
- **Contract (store)**: the control store's rules, written once above the storage trait.
  [state-store](../state-store/README.md)
- **Control socket**: the scheduler's socket for `scheduler status`, `halt`, `resume`, `repin` and related
  requests. [spira-runtime](../spira-runtime/README.md)
- **Control store**: the revisioned key-value store of control-plane state, one SQLite file opened by
  `spira-lc serve` alone. [stores](components/stores.md)
- **Core statute**: a statute printed in full in every session prompt; the rest appear as slugs.
  [rule](../rule/README.md)
- **Coverage ledger**: the open and close rows of every code review draw. [cr](../cr/README.md)
- **Coverage matrix**: the join of the use-case catalogue and the coverage tests declare.
  [test-plan](../test-plan/README.md)
- **Covers**: the header line by which a shell suite claims files, functions or use cases.
  [suite-select](../suite-select/README.md)
- **`current`**: the symlink `<releases>/current` naming the release in force. [release](../release/README.md)
- **Cursor**: a saved position that makes a repeated read incremental: lines of a watched log already read,
  a transcript offset, an archive offset. [watchd](../watchd/README.md), [ctx-meter](../ctx-meter/README.md)
- **Cut**: (1) choosing a round's members and building its merged tree; (2) creating a release tag.
  [batcher-cut](../batcher-cut/README.md), [scripts, units and workflows](components/scripts-units-and-workflows.md)
- **Cutover mode**: holding a stopped world by pausing every lane of every repository in place of the halt
  stamp. [spira-world](../spira-world/README.md)
- **Day file**: one SQLite file per UTC day holding that day's receipts or audit events.
  [state-store-sqlite](../state-store-sqlite/README.md)
- **Dead-man**: the alarms pass's check that the goodput pass is still running. [incident](../incident/README.md)
- **Decision class**: a kind of shell command the statute hook treats as a decision and shows statutes
  for, once per 600-second window. [statute-check](../statute-check/README.md)
- **Decline**: a dwarf exiting 0 before claiming (capacity, halted, stopped, draining, paused).
  [dwarf](../dwarf/README.md)
- **Delivery**: one attempt to land a bead, with its own state machine. [lifecycle](components/lifecycle.md)
- **Delivery line**: `[sub:<id>] <topic> k=v … — <note>`, one piece of news as a session reads it.
  [spira-sub](../spira-sub/README.md)
- **Deny list**: the tests switched off at an instant, fixed when a gate or pass starts: disabled tests do
  not run, quarantined ones cannot fail a run. [test-registry](../test-registry/README.md)
- **Dependency tier**: the class of an external program in `spira/deps.toml` (`runtime`, `optional`,
  `operator`, `dev`, `release`). [doctor](../doctor/README.md)
- **Direct mode**: `spira-lc` or its client running in-process, one program per call, when no socket is
  configured; for fixtures. [spira-store](../spira-store/README.md)
- **Directed claim**: a claim on one named bead that ignores holds, blockers and pool caps.
  [dwarf](../dwarf/README.md)
- **Dismissal**: deleting an ask's mail, treated as taking its default. [mail](../mail/README.md)
- **Disposition**: (1) the single outcome a dwarf's teardown picks for a session; (2) the cleanup sweep's
  decision for a branch (send, reap, archive, keep, orphan). [dwarf](../dwarf/README.md), [hel](../hel/README.md)
- **Divergence**: (1) the first event at which a re-derived simulator run differs from the recorded one;
  (2) disagreement between the suspension record and unit state.
  [simulator](components/simulator.md), [spira-ctrl](../spira-ctrl/README.md)
- **Door**: the sanctioned tool for a guarded resource, listed in `spira/doors.toml`; a session reaching
  for the resource by hand is shown the door. [statute-check](../statute-check/README.md)
- **Drain**: (1) stopping new work while live dwarves finish, marked by `<run>/world.draining`; (2) deferred
  store cleanup in small steps; (3) one pass settling pending issue closeouts.
  [spira-world](../spira-world/README.md), [state-store-sqlite](../state-store-sqlite/README.md)
- **Drift**: turns in an interactive session since the archivist last covered it.
  [archivist](../archivist/README.md)
- **Drill**: restoring the off-box copy and independently folding the audited writes, requiring equal
  results. [state-store-sqlite](../state-store-sqlite/README.md)
- **Durable copy**: the on-disk backup of a RAM-backed planning store. [store-persist](../store-persist/README.md)
- **Dwarf**: one worker session: a process that claims a bead, runs an agent against it and accounts for
  the result. [dwarves and work](components/dwarves-and-work.md)
- **Effect**: an action outside the scheduler process requested by a handler, journaled with a deadline and
  an idempotency key; its outcome returns as an event. [runtime](components/runtime.md)
- **Effect class (effector class)**: the permit pool an effect runs under: store, unit, git, forge, host,
  container or broker. [runtime tasks](components/runtime-tasks.md)
- **Effect double**: a closure that answers one effect of a task in place of the real implementation.
  [sim](../sim/README.md)
- **Effect ledger**: the store's record that stops a remedy or mail running twice across a restart.
  [spira-runtime](../spira-runtime/README.md)
- **Eject**: removing one member from a round; an ejected red tip cannot re-enter without absolution.
  [queue](../queue/README.md)
- **Elastic**: a rune that scales up to the fleet maximum. [dwarves and work](components/dwarves-and-work.md)
- **Envelope**: (1) the keys every lifecycle event carries: `expect`, `version`, `actor`, `kind`; (2) the
  keys every observation row carries: `ts`, `host`, `family`.
  [lifecycle](../lifecycle/README.md), [tsd](../tsd/README.md)
- **Episode**: one classified stranded partition standing continuously. [strand](../strand/README.md)
- **Escalation model**: the stronger model a persona declares (`persona.<name>.escalation_model`); a bead's
  claim runs on it after the bead has been rejected twice. [dwarves and work](components/dwarves-and-work.md)
- **Event**: (1) in the scheduler, a record with id, stream, kind, time and cause, the only input a handler
  receives; (2) in lifecycle, a request to move a row, naming the state and version the sender read.
  [runtime](components/runtime.md), [lifecycle](components/lifecycle.md)
- **Evidence pack**: what a mender is given: the output tail, the implicated members and known environment
  signatures. [mender](../mender/README.md)
- **Exit 75 / 77**: no verdict (the thing was not tested) / skipped.
  [scripts, units and workflows](components/scripts-units-and-workflows.md)
- **Expectation**: a query over a simulator trace that must return a row by the end of the run.
  [simulator](components/simulator.md)
- **Express**: a flag on a lifecycle row that puts the bead first in claim order.
  [spira-claim](../spira-claim/README.md)
- **Fact**: a per-bead record of something that happened (an attempt, poison, kept logs); a git fact is a
  cached answer from git. [spira-lc](../spira-lc/README.md)
- **Family**: (1) a named series of observation rows, held as a file under `<run>/tsd/` or in the metrics
  store; (2) one slice of the scheduler's task table (`CORE`, `a` to `g`), with no behaviour.
  [tsd](../tsd/README.md), [runtime tasks](components/runtime-tasks.md)
- **Fast tier**: the rebase, lint and build check a dwarf runs on a submitted branch before handing over.
  [dwarf](../dwarf/README.md)
- **Fence**: (1) a check of the tree that runs no tests and must report a non-zero count of things checked;
  (2) in the store, the proof of holding a lock (resource name plus token) that a write must carry.
  [gates and tests](components/gates-and-tests.md), [stores](components/stores.md)
- **Fenrir**: the label under which an incident reference that keeps recurring is escalated.
  [incident](../incident/README.md)
- **Filing**: (1) creating a bead under the filing contract; (2) one JSON finding in a product host's
  outbox. [bead](../bead/README.md), [filings-collect](../filings-collect/README.md)
- **Filing contract**: the rules a bead must meet to enter the graph: persona, repository, lane admission,
  guards, build spec, reviewed draft. [bead](../bead/README.md)
- **Finalizer / owner reference**: store marks that delay a key's deletion until cleared, and that let a
  key whose owners are gone be collected. [state-store](../state-store/README.md)
- **Finding**: one result of a check: a `spira-lint` line, a skew finding, a code review verdict.
  [spira-lint](../spira-lint/README.md), [skew](../skew/README.md)
- **Fixture config**: `spira/testlib/complete.toml`, every registered key with a fixture value.
  [spira](../spira/README.md)
- **Fixture container**: the isolated, network-less container holding an installed harness for tests.
  [testenv](../testenv/README.md)
- **Fleet ceiling**: the cap on live dwarves across all runes; the task pool is the cap on task-rune
  dwarves. [spira-world](../spira-world/README.md)
- **Flip**: a test that fails then passes on the same tree; it is disabled and a fix bead is filed.
  [gate](../gate/README.md)
- **Foreign harness**: a vendored copy of the harness in another repository; a gate fence refuses branches
  that change one. [skew](../skew/README.md)
- **Forge**: the code-hosting service; also the crate that is the only seam onto it. [forge](../forge/README.md)
- **Fork edge / fork fence**: a place where one harness program starts another, which must be declared;
  `forge::fork_scan` asserts a crate starts nothing undeclared. [forge](../forge/README.md)
- **Fragment**: one probe's answer in a collector tier, with status `ok`, `stale`, `error` or `timeout`.
  [cockpit-collect](../cockpit-collect/README.md)
- **Gate**: one judgement of one branch merged onto its landing ref. [gates and tests](components/gates-and-tests.md)
- **Gate definition (`gate.steps`)**: the tree-owned file listing `step`, `bin` and `own` directives.
  [gate](../gate/README.md)
- **Gate key**: the identity of the gate verdict that certified a tip. [lifecycle](../lifecycle/README.md)
- **Gate label**: the label marking a placeholder bead that only blocks a dependent. [groomer](../groomer/README.md)
- **Gate queue**: the `inbox`, `claimed/<slot>` and `done` directories under `<run>/gate-worker/` through
  which the landing pass hands branches to gate workers. [gate-worker](../gate-worker/README.md)
- **Goal**: `<bead>:<STATE>`, the state a scenario's run must reach. [simulator](components/simulator.md)
- **Goodput loop**: the periodic pass that ranks the gaps in published sections by cost in landed beads and
  writes one intent per gap for the section's owner. [reconciler-engine](../reconciler-engine/README.md)
- **Halt / resume**: scheduler events that hold every work-plane effect in order and release them.
  [runtime](components/runtime.md)
- **Halt stamp**: `<run>/world.halted`, which makes a stop survive a scheduler restart.
  [spira-world](../spira-world/README.md)
- **Hand on**: a dwarf ending its work on a bead by pushing `spira/<bead>` and submitting.
  [rounds and landing](components/rounds-and-landing.md)
- **Handler**: a pure function from an event and its stream's history to commands; a task is a registered
  handler. [runtime](components/runtime.md)
- **Handover**: `release` replacing itself with the target release's own `release` program.
  [release](../release/README.md)
- **Head**: (1) the revision of the control store's last committed transaction; (2) a round's merged commit,
  built on its base. [stores](components/stores.md), [queue](../queue/README.md)
- **Heartbeat**: (1) the dwarf thread that renews the lease and notices lapse, thrash and stop requests;
  (2) the scheduler task that pings a URL; (3) the watchdog notification a service sends its manager.
  [dwarf](../dwarf/README.md), [runtime tasks](components/runtime-tasks.md)
- **Held effect**: a work-plane effect requested under a halt, journaled and run on resume.
  [runtime](../runtime/README.md)
- **History ring / floor**: the bounded in-memory record of recent store commits, and the oldest revision
  it holds; a read or watch below the floor is told `too_old` and must list again.
  [state-store](../state-store/README.md)
- **Hold**: a mark on a lifecycle row that stops the bead being claimed; kinds `poison`, `ask`, `wait`,
  `manual`. [lifecycle](components/lifecycle.md)
- **Holder**: (1) the identity on a claimed row; (2) whoever is working in a worktree, as witnesses show.
  [dwarf](../dwarf/README.md), [hel](../hel/README.md)
- **Host slot**: the kernel lock allowing one host round at a time; a pass that finds it taken waits for
  it within the round's wall and is then refused. [round-vm](../round-vm/README.md)
- **Hotfix**: an activation of an unlanded commit, recorded with a reason; it blocks plain activations
  until landed. [release](../release/README.md)
- **Incident**: a bead for a fault, one per reference, deduplicated by `incident`.
  [detection and repair](components/detection-and-repair.md)
- **In-flight marker**: the file naming the handler call under way, read after a crash to count a stall.
  [runtime](../runtime/README.md)
- **Instance**: a named installation on a machine (`prod` by default); part of every unit name.
  [configuration and releases](components/configuration-and-releases.md)
- **Intake**: the ways work enters the bead graph without the operator typing it. [intake](components/intake.md)
- **Intake row**: the control-store record holding a raised finding until it is filed as an incident.
  [incident](../incident/README.md)
- **Integration tier**: the tests in a crate's `tests/` targets, enabled by the `integration` feature.
  [gates and tests](components/gates-and-tests.md)
- **Intent**: the goodput loop's instruction to a section's owner to close one gap.
  [desired-state](../desired-state/README.md)
- **Invariant**: (1) a query over a simulator trace whose rows are violations; (2) a condition a reconciler
  checks each pass. [simulator](components/simulator.md), [reconciler](../reconciler/README.md)
- **Journal**: the scheduler's durable record of task state, open effects, schedule and poison rows, kept
  under `runtime/` in the control store. [runtime](components/runtime.md)
- **Jump (on open)**: advancing the store's head by 1,000 at each open so no revision is issued twice after
  a power cut. [state-store-sqlite](../state-store-sqlite/README.md)
- **Keep list**: the units a world stop never stops: the scheduler, the stores and the watchdog.
  [spira-world](../spira-world/README.md)
- **Key registry**: `spira/conf.d/` and `conf.toml.d/`, one file per configuration key; a key no file
  declares does not exist. [spira-config](../spira-config/README.md)
- **Kind (mail)**: a message type (`question`, `decision`, `suit`, `note`, `report`, `alert`, `event`) with
  required headers and sections. [mail](../mail/README.md)
- **Kit / site**: the shared crate consuming repositories depend on, and such a repository.
  [kit-bump](../kit-bump/README.md)
- **Land mode**: the word saying how a repository's work reaches its landing ref: `push`, `pr`, `hold`,
  `queue.local`, `queue.forge` (also written `queue`). [rounds and landing](components/rounds-and-landing.md)
- **Landing contract**: the clauses a worked-on repository must meet. [repo-contract](../repo-contract/README.md)
- **Landing ref**: the branch that counts as a repository's current state; everything is judged merged
  onto it. [rounds and landing](components/rounds-and-landing.md)
- **Lane**: the set of beads a rune's label predicate selects; also called a partition.
  [dwarves and work](components/dwarves-and-work.md)
- **Lapse**: a still session past its lease. [dwarf](../dwarf/README.md)
- **Last will**: the `gone` value the broker publishes itself when a client's connection dies.
  [spira-pub](../spira-pub/README.md)
- **Launcher**: (1) the script `concierge.sh` writes to start the agent client; (2) in the test plan, a
  command started by something outside the harness. [cockpit](components/cockpit.md),
  [test-plan](../test-plan/README.md)
- **Launcher `PATH`**: `<release>/bin`, `<release>/spira`, the tool environment and the system directories;
  every unit and child gets exactly this. [configuration and releases](components/configuration-and-releases.md)
- **Layout server**: the default terminal server holding the operator's sessions, separate from the
  Concierge's. [cockpit](components/cockpit.md)
- **Lease**: (1) the expiry on a claim, renewed by the dwarf's heartbeat; (2) a process's hold on a round
  machine or on driving a round. [lifecycle](components/lifecycle.md), [round-vm](../round-vm/README.md)
- **Ledger**: an append-only record; in particular `<run>/dwarf-ledger.log` (dwarves born, awake, done) and
  the map from repository and runtime to its bump bead. [dwarf](../dwarf/README.md)
- **Leg**: a long step of a task run as a transient unit and ended by `unit.ran`.
  [runtime tasks](components/runtime-tasks.md)
- **Lifecycle row**: the record of a bead's state, tip, holder, holds and version, at `lifecycle/<id>` in
  the control store. [lifecycle](components/lifecycle.md)
- **Lifecycle store**: the service `spira-lc serve` together with the control store it owns; the name most
  component documents use for "where state is asked and changed". [spira-lc](../spira-lc/README.md)
- **Live amendment**: a change sent to a working dwarf, which must acknowledge it before any other tool
  call. [work](../work/README.md)
- **Lock**: a key under `locks/` in the control store with a time to live. [state-store](../state-store/README.md)
- **Loom**: the read-only web view over the stores and the cockpit's snapshot files, served by `loom`.
  [loom](../loom/README.md)
- **Loop world**: a `driver = "loop"` scenario: the scheduler's real task registrations in one process, with
  every effect a double. [simulator](components/simulator.md)
- **Lost effect**: an effect open at a scheduler restart, reported to its task as timed out with the body
  `lost at restart`. [runtime](../runtime/README.md)
- **Mailbox**: a maildir directory (`tmp`, `new`, `cur`) under the mail root. [mail](../mail/README.md)
- **`MANIFEST`**: a release's record of its commit and a checksum per file. [release](../release/README.md)
- **Margin reader**: the external web application in which the operator reads documents and comments on
  line ranges. [margin-client](../margin-client/README.md)
- **Mechanical conflict**: a rebase conflict a fixed rule resolves. [rebase-stale](../rebase-stale/README.md)
- **Member**: one bead, with its tip, in a round; a provisional member was cut straight from `SUBMITTED`.
  [queue](../queue/README.md)
- **Mender**: a dwarf assigned to judge one failing suite of a round pass; its outcome is `mended`,
  `environment`, `flaky`, `unsure` or `return`. [mender](../mender/README.md)
- **Mending**: the lifecycle record of one failed suite of one pass, keyed `batch#pass#suite`.
  [lifecycle](components/lifecycle.md)
- **Missed wake-up**: a store change found only by the periodic sweep, reported as `wake.sweep_found`.
  [runtime](../runtime/README.md)
- **Mode (observe / act)**: per task, whether effects are recorded as shadowed or run; set in
  `SPIRA_TASK_MODES`, with no default. [runtime tasks](components/runtime-tasks.md)
- **`model-bin`**: the release directory of links to the programs a dwarf's agent may call.
  [release](../release/README.md)
- **Named refusal**: a read error with a stable leading name, returned in place of an empty answer.
  [spira-otel](../spira-otel/README.md)
- **On-demand unit**: a oneshot unit nothing enables; a scheduler task or another program starts it.
  [systemd](../systemd/README.md)
- **Operator**: the person who owns the installation, reads the cockpit and answers asks.
  [cockpit](components/cockpit.md)
- **Operator's door**: the checks `mail send` applies to anything addressed to the operator.
  [mail](../mail/README.md)
- **Ops document**: `snapshot.json` in the runtime directory, written by the scheduler and drawn by the ops
  pane and the web view. [cockpit](components/cockpit.md)
- **Ops pane / session pane / mail pane**: the cockpit's three panes: the lifecycle tree, the Concierge,
  and the mail client. [cockpit](components/cockpit.md)
- **Orphan**: (1) a use case that something used to cover and nothing covers now; (2) a round or worktree
  whose driver or holder is gone. [test-plan](../test-plan/README.md), [hel](../hel/README.md)
- **Outbox**: the control store's on-disk change log the shipper reads, one checksummed record per commit.
  [state-store-sqlite](../state-store-sqlite/README.md)
- **Overlay**: an operator file replacing a rune template, one section of it, or a built-in block.
  [dwarf](../dwarf/README.md)
- **Pacing**: per-repository holding of rounds after a red, back-off on harness faults, and paging of an
  orphaned round. [batcher-cut](../batcher-cut/README.md)
- **Partition**: the set of beads one rune may claim; see lane. [strand](../strand/README.md)
- **Pass**: (1) one numbered run of the tests over a round's current head, with `build` and `suites`
  phases; (2) one run of a periodic job. [rounds and landing](components/rounds-and-landing.md)
- **Pass record (`cert-pass`)**: the one row written per pass of a round, keyed by repository, round and
  pass number. [tsd](../tsd/README.md)
- **Patch id**: the fingerprint by which two tips are recognised as the same change. [sift](../sift/README.md)
- **Pause / reservation**: stopping named lanes of one repository; keeping named beads unclaimed.
  [spira-world](../spira-world/README.md)
- **Pending closeout**: a store row recorded when a bead filed from an issue reaches a terminal state, so
  the issue can be commented on and closed. [gh-intake](../gh-intake/README.md)
- **Persona**: the role a session plays, defined by its rune. [dwarves and work](components/dwarves-and-work.md)
- **Phase**: the part of a round pass: `build`, then `suites`. [rounds and landing](components/rounds-and-landing.md)
- **Pilgrimage**: the repeated customer-style walk of a shipped feature until one walk is clean; it walks
  the real system: a deployed site, or the production installation read-only. [pilgrimage](../pilgrimage/README.md)
- **Pin**: a language version named in one of a repository's pin files. [runtime-watch](../runtime-watch/README.md)
- **Pinned settings / re-pin**: configuration the scheduler reads once at start, and rereading one key in
  the running loop. [spira-runtime](../spira-runtime/README.md)
- **Place**: where a round pass ran: a round machine or the host. [round-vm](../round-vm/README.md)
- **Plane**: (1) for an effect, `Work` (held during a halt) or `Signal` (keeps running); (2) for a unit,
  the `[X-Spira] Plane=` class (`work`, `observability`, `maintenance`) that `world` selects by.
  [runtime](components/runtime.md), [spira-world](../spira-world/README.md)
- **Planning store**: the Dolt SQL server holding bead content and statute and runbook texts, reached only
  through the content door. [stores](components/stores.md)
- **Planning watermark / skew guard**: a sequence stamped in both stores; repair sweeps run only while the
  two agree within a limit. [spira-lc](../spira-lc/README.md)
- **Pointer**: a `moved`, `merged` or `retired` row saying where an old statute number or slug went.
  [rule](../rule/README.md)
- **Poison**: (1) a hold placed when charged attempts reach the threshold, lifted only with a stated cause;
  (2) a poison row, the scheduler's record of a quarantined stream.
  [spira-claim](../spira-claim/README.md), [runtime](../runtime/README.md)
- **Pool**: (1) the certified tips waiting for a round in one repository; (2) the set of round machines.
  [rounds and landing](components/rounds-and-landing.md), [round-vm](../round-vm/README.md)
- **Port**: a trait between harness code and the operating system (clock, randomness, processes, files,
  sockets) with a real and a simulated implementation. [ports](../ports/README.md)
- **Positive control**: a check made to fail on purpose, proving it can fail; hence the rule that a check
  which found nothing to check is a failure to judge. [gates and tests](components/gates-and-tests.md)
- **Preflight**: the `doctor` run and guards before the installer changes anything.
  [install](../install/README.md)
- **Presence topic**: `publisher/<name>` or `subscriber/<name>`, holding `up` or `gone`.
  [spira-pub](../spira-pub/README.md)
- **Probe**: (1) a read-only request a task makes, kept in memory, never journaled, run even in observe
  mode and under a halt; (2) a collector function returning `KEY=value` pairs for the cockpit; (3) the read
  of a simulated world taken after each event.
  [runtime tasks](components/runtime-tasks.md), [cockpit-collect](../cockpit-collect/README.md)
- **Product host**: a machine running a deployed product that writes findings for the harness to collect.
  [filings-collect](../filings-collect/README.md)
- **Production locator**: an environment variable whose presence makes world-building refuse.
  [simulator](components/simulator.md)
- **Projection**: (1) an in-memory copy of hot store records kept current by watch, refusing reads when
  stale; (2) a handler's view of its own stream. [store-view](../store-view/README.md),
  [runtime](../runtime/README.md)
- **Promotion**: closing an untrusted issue record and filing a work bead once a login with write access
  accepts it. [gh-intake](../gh-intake/README.md)
- **Publish pull request**: the pull request carrying a `queue.local` repository's local landings to the
  forge. [queue](../queue/README.md)
- **Quarantine**: (1) setting one scheduler stream aside after a panic, a refusal or repeated stalls;
  (2) the test state in which a test runs but cannot fail a run.
  [runtime](../runtime/README.md), [test-registry](../test-registry/README.md)
- **Queued modes**: `queue.local` and `queue.forge` together. [rounds and landing](components/rounds-and-landing.md)
- **Raw event**: a lifecycle event a program builds itself and sends with `spira-lc event`, as opposed to a
  caller verb that reads the row first. [lifecycle](components/lifecycle.md)
- **Reactive rune**: a rune started in response to an event, outside the task pool.
  [dwarves and work](components/dwarves-and-work.md)
- **Ready set**: the beads a rune could claim now. [spira-claim](../spira-claim/README.md)
- **Reap log**: the line-per-attempt record of worktree and branch deletions. [hel](../hel/README.md)
- **Receipt**: the stored record of a request id under `requests/`. [state-store](../state-store/README.md)
- **Reconcile (mail)**: applying a reply to the beads it answers, step by step, with a ledger.
  [mail](../mail/README.md)
- **Reference**: the deduplication key of a finding or incident. [incident](../incident/README.md)
- **Refusal / refused**: a typed "no" from a state machine or the store (exit 3); the row is unchanged and
  the request is not retried. [lifecycle](components/lifecycle.md)
- **Release**: the read-only directory `<releases>/<sha>` holding one commit's programs, scripts and unit
  templates. [configuration and releases](components/configuration-and-releases.md)
- **Release state**: `cut`, `accepted`, `published`, `activated` or `rolled_back`. [release](../release/README.md)
- **Remedy**: a deterministic fix a detector applies once per occurrence, checked on the next pass.
  [detection and repair](components/detection-and-repair.md)
- **Repeat guard**: refusal of operator mail with the same sender, subject and mailbox inside a window.
  [mail](../mail/README.md)
- **Replay**: repeating a seeded run, re-deriving a kept world's run, or putting captured history on the
  virtual clock. [simulator](components/simulator.md)
- **Reply / resolve**: answering a bead's ask and lifting its hold; closing an ask that no longer applies.
  [cockpit](components/cockpit.md)
- **Repo map / repository registry**: the `[repo.*]` tables naming each worked-on repository, its land mode
  and landing ref; the repo map is their generated text mirror. [spira-config](../spira-config/README.md)
- **Request id**: a caller-chosen id on a store write; a repeat is answered with the first result and
  changes nothing. [stores](components/stores.md)
- **Requeue cause**: the recorded reason a bead returned to the queue, which decides whether the attempt is
  charged. [spira-claim](../spira-claim/README.md)
- **Resident publisher**: a long-lived publisher that republishes what it holds when the broker returns and
  whose absence subscribers are told about. [spira-pub](../spira-pub/README.md)
- **Residue rule**: a bead closed with no landing evidence is classified `DROPPED`.
  [lifecycle](../lifecycle/README.md)
- **Restart reason**: why activation restarts a service: its start line, program bytes, keys read or
  script inputs changed. [release](../release/README.md)
- **Retained**: kept by the broker as the latest value of a topic and sent to later subscribers.
  [messaging and law](components/messaging-and-law.md)
- **Retention floor**: the fewest days an observation family is kept, equal to the longest window any
  reader queries. [tsd](../tsd/README.md)
- **Retirement record**: the record stored when a statute or runbook is removed. [rule](../rule/README.md)
- **Review unit**: what a code review draw selects: a module, trait, boundary, script or persona.
  [cr](../cr/README.md)
- **Revision**: a pair `(main, sub)`; each store transaction takes the next `main`, and `sub` orders the
  keys inside it. [stores](components/stores.md)
- **Round**: a batch of certified branches merged into one tree and tested together before landing; a
  staged round is prepared behind a running one, a stacked round is built on one still being certified.
  [rounds and landing](components/rounds-and-landing.md)
- **Round machine**: the place a round's pass runs when it does not run on the host: a virtual machine
  cloned from a template on the local hypervisor and destroyed afterwards. [round-vm](../round-vm/README.md)
- **Run (revision-log run)**: one uploaded object holding a contiguous range of store commits.
  [state-store-sqlite](../state-store-sqlite/README.md)
- **Run metrics**: the count and duration a program pushes once per invocation; a process that left without
  finishing is reported as an unrecorded exit. [spira-otel](../spira-otel/README.md)
- **Runbook (SOP)**: a structured procedure for a known failure, with `SYMPTOM`, `CHECK`, `FIX` and optional
  `MATCH`, `METRIC`, `RUN`, stored under `sop-<name>`. [sop](../sop/README.md)
- **Rune**: a persona: a key file (`<name>.rune`) plus a prompt template (`<name>.md`).
  [dwarves and work](components/dwarves-and-work.md)
- **Salvage**: saving a worktree's uncommitted work under `<run>/reaped/` before removal. [hel](../hel/README.md)
- **Scenario**: a TOML file describing a simulator run: a world scenario, a loop world or a call world.
  [simulator](components/simulator.md)
- **Scheduler**: the single long-running `spira-runtime` process that hosts every task of the loop.
  [runtime](components/runtime.md)
- **Scope label**: the installation's label that every lane predicate must include.
  [dwarves and work](components/dwarves-and-work.md)
- **Scripted unit**: a simulated unit that ends at a scripted virtual time with a scripted exit.
  [sim](../sim/README.md)
- **Seal / unseal**: posting a code review with the Concierge's reading held back, and recording that the
  operator published. [cr](../cr/README.md)
- **Section**: a component's published description of itself in the desired-state schema, which the
  goodput loop reads. [desired-state](../desired-state/README.md)
- **Seed**: (1) the one number from which the simulator draws every decision it makes; (2) a bead filed
  into a scenario; (3) building a durable copy for the first time.
  [simulator](components/simulator.md), [store-persist](../store-persist/README.md)
- **Send-back**: returning a screened bead to its dwarf with evidence. [sift](../sift/README.md)
- **Sentinel**: the library of the scheduler's periodic judgements about the bead graph and the dwarf
  fleet (which runes to start dwarves for, which leases are stale), behind the tasks `sentinel-call` and
  `sentinel-pass`. [sentinel](../sentinel/README.md)
- **Shadow**: a detector or task runs and records what it would do while a key holds the action back; a
  shadowed effect is the record of an effect an observe-mode task would have run.
  [detection and repair](components/detection-and-repair.md)
- **Shell layer**: the uncompiled part of the harness under `spira/`, shipped beside `bin/` in every
  release. [spira](../spira/README.md)
- **Shim**: a script that sources configuration and hands over to the binary of the same name.
  [spira](../spira/README.md)
- **Shipper / shipping**: staging snapshots and revision-log runs of the control store and uploading them
  off the machine, put-only. [state-store-sqlite](../state-store-sqlite/README.md)
- **Sift / screen**: the cheap per-tip judgement before a round: does it merge, is it a duplicate, is it
  stacked on rework, does it break policy. [sift](../sift/README.md)
- **Single-flight**: at most one live dwarf of a rune, or one pass of a task, at a time.
  [runtime tasks](components/runtime-tasks.md)
- **Skew**: a difference between the activated release and the latest, or between installed units and the
  rendered templates. [skew](../skew/README.md)
- **Slay**: stopping one dwarf and leaving its bead and work in a true state.
  [spira-world](../spira-world/README.md)
- **Slice**: a directory of records captured from the harness's own history, used by the history replay.
  [sim](../sim/README.md)
- **Snapshot**: (1) the answer of a task's observe probe, the input to `decide`; (2) a compacted copy of
  the whole control store at one revision; (3) the cockpit's ops document as read.
  [runtime tasks](components/runtime-tasks.md), [state-store-sqlite](../state-store-sqlite/README.md)
- **Source**: a component on the scheduler's loop that submits events from outside the engine: mail, unit
  ends, store changes, the review feed. [runtime tasks](components/runtime-tasks.md)
- **Stack / stack proposal**: the certified but unlanded prerequisites a bead is built on, and the set a
  claim would be built on. [spira-claim](../spira-claim/README.md)
- **Staleness bound**: how long a projection may go unconfirmed by the store before its reads are refused.
  [store-view](../store-view/README.md)
- **Stall**: a handler call in flight when the scheduler process died. [runtime](../runtime/README.md)
- **Stand-in**: the simulator binary linked under another tool's name inside a world; the stub agent plays
  scripted steps where the coding agent would run. [simulator](components/simulator.md)
- **Standing condition / sustain period**: a watchtower probe result that describes a state, and how long
  it must stand before it is raised. [watchtower](../watchtower/README.md)
- **State (message class)**: a fact that stays true until replaced; published retained.
  [spira-pub](../spira-pub/README.md)
- **Status document**: the JSON the scheduler serves from `scheduler status`: halt state and per-task and
  per-class figures. [spira-runtime](../spira-runtime/README.md)
- **Status line**: the one line under a client session, printed by `ctx-meter line` from a status file the
  scheduler prepares. [ctx-meter](../ctx-meter/README.md)
- **Statute**: a standing rule, one paragraph, stored under `law-<slug>`.
  [messaging and law](components/messaging-and-law.md)
- **Statute book / code**: the generated tree of Parts and numbered sections in the wiki.
  [rule](../rule/README.md)
- **Statute registry (guards)**: rows mapping decision text to a statute to show or refuse on.
  [statute-check](../statute-check/README.md)
- **Statute shelf / mirror**: the directory of `law-*.txt` files readers use in place of the store.
  [rule](../rule/README.md)
- **Step**: (1) one command of the gate's chain in `gate.steps`; (2) a command scheduled once at a virtual
  time in a scenario. [gate](../gate/README.md), [simulator](components/simulator.md)
- **Stream**: the named sequence an event belongs to; each task owns one. [runtime](../runtime/README.md)
- **Subscription**: a standing topic filter, or a timed reminder, held by `spira-sub run`.
  [spira-sub](../spira-sub/README.md)
- **Suite**: a shell test script `test-*.sh` with header comments stating what it covers; the harness's own
  tree has none. [gates and tests](components/gates-and-tests.md)
- **Superseded release**: the state of a long-running process whose release is no longer `current`; it
  exits to be restarted. [foundations](components/foundations.md)
- **Supply section**: the groomer's section on the day's filings and claimable work.
  [groomer](../groomer/README.md)
- **Suspension**: a recorded, deliberate switching-off of a unit or condition, which repair tasks respect.
  [spira-ctrl](../spira-ctrl/README.md)
- **Sweep**: (1) the scheduler's periodic pass that ticks tasks whose reads moved without a wake-up; (2) a
  persona session with no bead, such as the ops sweep; (3) watchtower's one-screen reading for the ops
  persona. [runtime](components/runtime.md), [watchtower](../watchtower/README.md)
- **Takeover**: a reservation of a bead for one named owner. [lifecycle](../lifecycle/README.md)
- **Tally**: (1) the count, by program name, of child programs started while one effect ran; (2) folds of
  the audit log (`stays`, `edges`, `refusals`, `landed`) that answer read models.
  [ports](../ports/README.md), [spira-lc](../spira-lc/README.md)
- **Task**: a named handler registered with the scheduler, declared as one row of its task table.
  [runtime tasks](components/runtime-tasks.md)
- **Test id**: `t` plus six characters, the stable identity of a Rust test independent of its name.
  [spira-test-id](../spira-test-id/README.md)
- **Test sandbox**: the enclosure `tools/test-sandbox/runner` runs tests in: read-only root, no network.
  [gates and tests](components/gates-and-tests.md)
- **Thrash**: a session's turns advancing while its deliverable does not move. [dwarf](../dwarf/README.md)
- **Tick**: the event that starts one pass of a task. [runtime tasks](components/runtime-tasks.md)
- **Tier**: (1) a group of collector probes run on one cadence (5, 60 or 600 seconds); (2) the unit or
  integration test tier; (3) a use-case tier, `T0` to `T4`.
  [cockpit-collect](../cockpit-collect/README.md), [gates and tests](components/gates-and-tests.md)
- **Tip**: the commit a bead was submitted at. [lifecycle](components/lifecycle.md)
- **Tool environment (`spira-env`)**: the pinned set of external programs built from the release's
  `flake.nix`. [configuration and releases](components/configuration-and-releases.md)
- **Topic / topic family**: a slash-separated name a value is published on; a family is the shape with
  variable levels written `+`. [messaging and law](components/messaging-and-law.md)
- **Trace**: (1) `<run>/<bead>.log`, a session's stream output; (2) the tables of events and snapshots a
  world scenario records. [dwarf](../dwarf/README.md), [simulator](components/simulator.md)
- **Transaction**: compares plus a then-branch and an else-branch, evaluated and applied at one head.
  [stores](components/stores.md)
- **Trigger bead**: a bead a scheduler task files on a schedule so that a tending rune has something to
  claim (`trigger.groom`, `trigger.warden`, `trigger.mimir`). [runtime tasks](components/runtime-tasks.md)
- **Turn**: one event's dispatch plus the single journal commit of everything it caused.
  [runtime](components/runtime.md)
- **Unit plane**: see plane.
- **Unit template**: a file under `systemd/` with `@NAME@` placeholders that `install` renders into an
  instance-suffixed unit. [systemd](../systemd/README.md)
- **Unit tier**: the tests in a crate's library and binary targets, one process per test.
  [gates and tests](components/gates-and-tests.md)
- **Untrusted record**: an inert bead for an issue from an author without access; no dwarf claims it.
  [gh-intake](../gh-intake/README.md)
- **Use case**: a stated behaviour with an id `UC-<area>-NN` that tests are measured against.
  [test-plan](../test-plan/README.md)
- **Verdict**: (1) of a gate: `PASS`, `FAIL`, `NO_VERDICT` or `BASE_FAIL`; (2) of a round pass: `green`,
  `red` or `incomplete`. [gates and tests](components/gates-and-tests.md),
  [rounds and landing](components/rounds-and-landing.md)
- **Verdict key**: the hash of the merged tree, the gate definition, the deny list and other inputs that
  identifies a cacheable gate verdict. [gate](../gate/README.md)
- **Version**: a lifecycle row's counter, raised by one per applied event and named by every event as its
  compare-and-swap token. [lifecycle](components/lifecycle.md)
- **Virtual time / virtual clock**: a millisecond counter that moves only when the simulation driver
  advances it; handed to child programs as `SPIRA_NOW`. [simulator](components/simulator.md)
- **Wake**: (1) a registration that runs a task when the store changes under declared key prefixes;
  (2) typing a line into the Concierge's prompt only when it is idle.
  [runtime tasks](components/runtime-tasks.md), [cockpit](components/cockpit.md)
- **Warm slot**: a worktree and container prepared ahead of time so a test run skips setup.
  [testenv](../testenv/README.md)
- **Watch**: a bounded long-poll on the store returning the events after a revision, or a progress
  revision. [stores](components/stores.md)
- **Watchdog**: the program on a timer, outside the loop, that restarts the scheduler when it is absent or
  wedged and pages after two starts. [watchdog](../watchdog/README.md)
- **Watcher**: a scheduler task that observes one condition and publishes it.
  [runtime tasks](components/runtime-tasks.md)
- **Wide event**: one structured log record per unit of work, carrying every attribute and the duration.
  [spira-otel](../spira-otel/README.md)
- **Witness**: evidence a worktree is held: a live pidfile, an unexpired lease, a working lifecycle state.
  [hel](../hel/README.md)
- **`work`**: the one program a dwarf's session uses to reach the stores, bound to the session's own bead.
  [work](../work/README.md)
- **Work request**: a `work` verb the store server recorded for the scheduler to run with `work-exec`.
  [spira-lc](../spira-lc/README.md)
- **World**: (1) everything the harness runs on one machine, as `world stop` and `world start` see it; (2) a
  scratch world, a marked directory holding a private release, repositories, stores and broker for the
  simulator. [spira-world](../spira-world/README.md), [simulator](components/simulator.md)
- **World scenario**: a scenario with no `driver` key: real programs in a scratch world, driven by the
  simulator's event loop. [simulator](components/simulator.md)
- **Worktree**: a bead's private git checkout at `<run>/worktree/<bead>` on branch `spira/<bead>`.
  [dwarf](../dwarf/README.md)
