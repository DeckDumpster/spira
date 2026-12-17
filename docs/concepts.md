# Concepts

This document introduces the ideas the harness is built from, in the order a newcomer needs them: what
each is, why it exists and where to read more. [Architecture](architecture.md) describes the same system
as processes, files and flows; the [glossary](glossary.md) defines every term in a line.

## What the harness is for

The harness turns written work items into commits on a repository's main line, using agent sessions as the
workers, with nobody watching. A work item is filed; a session is started for it, writes a change on a
branch and hands the branch over; the harness tests the change, merges it and, when the repository is the
harness itself, starts running the new code. It runs on one machine, for one operator, against one or more
registered repositories.

Three properties shape everything else:

- **Nothing lands unjudged.** A change reaches the main line only with a verdict on the exact tree that
  lands, and a check that could not run is reported as "could not tell", never as a pass.
- **State has one writer.** What state a piece of work is in is decided by one service applying fixed state
  machines, so two components can never both believe they own a step.
- **It repairs itself.** Detectors watch the loop, apply bounded remedies, file work items for faults that
  need thought, and reach a person only when nothing else is left.

## Work and its state

### Bead

A bead is a work item: a title, a body that states what is wanted, labels, a priority
and dependencies on other beads. Beads exist because an agent session knows only what it has been told; the
bead is the whole of what one session is asked to do. Bead content is kept in the planning store. Beads are
filed under a filing contract (a named persona, a repository, guards) by the `bead`
program, by intake from outside sources, by scheduler tasks, and by detectors that file incidents. A request
for a builder first gets a cover sheet from the `skuld` persona: what was expected, what "done" means, the
limits, what it waits for and a priority, added to the same bead above the request.

Read more: [dwarves and work](components/dwarves-and-work.md), [intake](components/intake.md).

### Lifecycle row and its states

Every bead has one lifecycle row in the control store. The row holds the bead's state, the commit it was
submitted at (its tip), who holds it, any holds on it, and a version counter. The row exists so that the
question "what may happen to this bead next" has exactly one answer. A change to a row is an event sent to
one service, `spira-lc`; the event names the state and version the sender read, and a pure state machine
accepts or refuses it. Two senders racing on one row cannot both win.

| State | Meaning |
|---|---|
| `OPEN` | Filed, with filing steps still to finish. |
| `READY` | May be claimed by a worker. |
| `WORKING` | Claimed; a worker session holds it under a lease. |
| `SUBMITTED` | The worker handed over a branch at a named tip. |
| `CERTIFIED` | That tip passed its gate alone. |
| `IN_DELIVERY` | The bead is a member of a round. |
| `REWORK` | A verdict sent it back; it will be claimed again. |
| `LANDED`, `SUPERSEDED`, `DROPPED`, `DONE` | Terminal: landed, replaced by another bead, abandoned, or finished without a landing. |

The machine holds a few rules itself, whoever sends the event:

- **Terminal is final.** No ordinary event moves a row out of `LANDED`, `SUPERSEDED`, `DROPPED` or `DONE`.
- **A verdict names one commit.** A submission must name a full 40-character commit id, and a gate or screen
  verdict must name the row's current tip or it is refused.
- **A red tip cannot come back.** After a gate or round ejects a tip as red, submitting or delivering that
  same tip is refused; the tree has to change. Two reasons are exempt because they say nothing about the
  tree: the branch could not be rebased, and the run timed out.
- **Only the holder renews.** A lease renewal or phase report from anyone but the current holder is
  refused, so a dead session's late renewal cannot extend its successor's lease.

Every answer from the service is one of four: applied, no such row, refused, or cannot tell. A refusal is a
normal answer, and it is recorded. A caller must
never read "cannot tell" as "no". The same service keeps four smaller machines beside the bead's: a
delivery (one attempt to land one bead), a batch (the record of a round), an ask and a mending (the repair
of one failed suite of a round).

Read more: [lifecycle](components/lifecycle.md), [stores](components/stores.md).

### Hold

A hold is a mark on a lifecycle row that stops the bead being claimed without changing its state. It exists
so that work can be paused for a stated reason and resumed by removing the reason. There are four kinds:
`poison` (too many charged failed attempts), `ask` (a question to the operator is open), `wait` (it waits on
something else) and `manual` (someone placed it by hand). An ask hold is lifted only by a reply or by
closing the ask, never by a plain unhold.

Read more: [lifecycle](components/lifecycle.md).

### Ask

An ask is a question or decision the harness is waiting on the operator for. It is filed as a bead that
tracks the question, mailed to the operator with a stated default, and it places an ask hold on the work
bead it concerns. Asks exist because the operator is the only source of some decisions, and a question
shown once on a screen is lost; an ask stands until it is answered, closed with its default taken,
withdrawn, or found to be settled by a fact. The ask has a state machine of its own with one open state and
three ends: `ANSWERED`, `DEFAULT_TAKEN` and `WITHDRAWN`.

Read more: [messaging and law](components/messaging-and-law.md), [cockpit](components/cockpit.md).

## Workers

### Rune and dwarf

A rune is a persona: a key file that says which beads the persona takes (by label), how its session is
configured and how long its lease is, plus a prompt template. A dwarf is one worker session started from a
rune: a process that claims a bead, runs an agent against it in a private git worktree, and accounts for
the result. The split exists so that the kinds of work are declared in files while each piece of work gets
a fresh, isolated session.

A session is run by an [agent](glossary.md): the program that drives the model, Claude Code unless a persona
names another. An [adapter](glossary.md) turns what that program writes into the session's
[saga](glossary.md): one record, an entry per line, that everything reading a session reads. An
[executor](glossary.md) decides where the session runs: `local`, on the dwarf's own host, or one a
deployment registers.

The `builder` rune implements beads. Other runes tend the system, for example `groomer` (edits the bead
graph), `ops` (works incidents) and `mender` (judges one failing suite of a round).

A dwarf's session reaches the stores through exactly one program, `work`, which is bound to the session's
own bead. Hooks around every tool call keep the session away from the queue, the stores and credentials.

Read more: [dwarves and work](components/dwarves-and-work.md).

### Claim and lease

A claim is the lifecycle event that gives one holder a bead. It is a compare-and-set, so when several
dwarves want one bead, one wins. A claim comes with a lease, an expiry the dwarf's heartbeat keeps renewing
while the session lives. The lease exists so that a dead session cannot keep a bead: when the lease lapses
and the holder is gone, the scheduler returns the bead to the state it was claimed from. Each session end
is recorded as charged to the bead or not; enough charged attempts poison the bead.

Rejections escalate. Each time a gate or round sends a bead back as red, the rejection is recorded. After
the second, the bead's next claim runs on the persona's `escalation_model`, when one is configured, with
the rejection history in its brief; a third rejection on that model holds the bead for the Concierge
instead of another claim.

Read more: [dwarves and work](components/dwarves-and-work.md), [lifecycle](components/lifecycle.md).

## Judging and landing

### Landing ref and land modes

A repository's landing ref is the branch that counts as its current state; finished work must arrive
there. Each registered repository also has a land mode, a word that says how work reaches the landing ref.

| Mode | How a branch lands |
|---|---|
| `push` | Gated alone, then merged into the landing ref and pushed. |
| `pr` | One pull request per branch; the forge's checks are the gate and its merge is the landing. |
| `hold` | Gated alone and recorded; a person lands it. |
| `queue.local` | Certified, then batched into a round judged on this machine; a green round moves a local landing ref, and a publish pull request carries it to the forge afterwards. |
| `queue.forge` (also written `queue`) | Certified, then batched into one pull request that the forge's checks judge and whose merge is the landing. |

The forge is the code-hosting service. Land modes exist because repositories differ in how much judgement
they need and where it can run; the harness lands its own repository with `queue.local`.

Read more: [rounds and landing](components/rounds-and-landing.md).

### Gate

A gate is one judgement of one branch merged onto its landing ref. It runs the fences (static checks that
run no tests and must report how much they checked), builds, and runs the tests the change needs. Its
definition is the file `gate.steps`, read from the tree being judged. A gate prints one verdict: `PASS`,
`FAIL`, `NO_VERDICT` (it could not judge) or `BASE_FAIL` (the landing ref itself is red). The gate exists to
keep a bad branch from costing a whole round, and it judges the merged tree because that, not the branch as
its author last saw it, is what would land.

Read more: [gates and tests](components/gates-and-tests.md).

### Round

A round is a batch of certified branches merged into one tree and tested together before landing. It
exists because branches that each pass alone can fail together; the round judges the tree that will
actually exist. A round is a record in the control store, and each run of the tests over its current head
is a numbered pass with a `build` phase and a `suites` phase, ending `green`, `red` or `incomplete`.

A red round is not sent back whole. Attribution finds which member owns each failure, that member is
ejected and returned to a dwarf with the evidence, and the survivors are judged again.

Read more: [rounds and landing](components/rounds-and-landing.md).

### Certificate

A tree certificate is a record that a named source (a gate pass or a green round) certified one exact
tree. Landing requires a certificate for exactly the tree that is about to become the landing ref. It
exists to make "nothing lands unjudged" a mechanical check and not a convention.

Read more: [gates and tests](components/gates-and-tests.md).

## Running a version of the harness

### Release and activation

A release is an immutable directory holding one commit's programs, scripts and unit templates, with a
manifest of checksums. The machine runs exactly one release at a time, named by a symlink called `current`.
Releases exist so that every running program and script belongs to the same commit, and so that changing
versions is one atomic step that can be undone.

Activation switches the machine to another release: it stages configuration changes the new release needs,
renders the service units against it, moves `current`, and restarts the services whose inputs changed. A
failure after the switch restores the previous release, units and configuration. When a round lands on the
harness's own repository, the binaries the round tested are built into a release and activated, so the
tested artifacts are the deployed ones.

Configuration belongs here too. Every setting is a registered key declared in one document, `spira.toml`;
an unregistered or undeclared key is refused, never defaulted, and the environment does not override it.

Read more: [configuration and releases](components/configuration-and-releases.md).

## The loop

### Scheduler, tasks and effects

The scheduler is the one long-running process, `spira-runtime`, that hosts every periodic and event-driven
job of the harness. Each job is a task: a pure handler that receives one event and its own recent history
and returns commands. A handler does no input or output. When it needs something done outside the process
(a store write, a unit start, a git or forge call, a publish) it asks for an effect, and the effect's
outcome comes back later as another event. A probe is a read-only effect that is kept in memory and never
recorded.

The scheduler takes events one at a time and commits everything one event caused in a single write to its
journal, which lives in the control store. This design exists for three reasons: a restart is cheap (the
scheduler reads its rows and continues, and an effect that was open is reported to its task as lost), one
switch stops all work, and the same tasks run unchanged in the simulator.

A task runs when its timer or calendar slot is due, when a store key it declared it reads has changed,
when a unit it started ends, or when another task or an outside source hands it an event. Read more:
[runtime](components/runtime.md), [runtime tasks](components/runtime-tasks.md).

### Observe, act and halt

Every task is listed in one configuration key as `observe` or `act`; there is no default. In `observe` a
task's probes run and each effect is recorded as shadowed without running, which lets a new or distrusted
task be watched before it is allowed to act.

A halt stops the work without stopping the scheduler. Effects are on one of two planes: a halt holds every
work-plane effect in the order requested, and lets signal-plane effects (mail, pages, published
conditions) run, so a stopped system can still report. A resume releases the held effects in order. The
operator's `world` program halts, resumes and drains (stop new work, let live dwarves finish).

Read more: [runtime](components/runtime.md).

## Telling people and sessions things

### Topics

A topic is a named value on the message bus, an MQTT broker on a local socket. Components publish short
JSON facts on topics: a bead's state, a round's last event, a standing condition, an alarm. A retained
topic holds the latest value until the thing it describes ends; other messages are passing events. Topics
exist so that a session can be told a fact when it becomes true and need not poll for it. A subscriber
process per session filters topics and delivers news into the session as lines, repeating a line until the
session's transcript shows it.

### Mail

Mail is a set of maildir mailboxes on disk. It carries prose written for a reader, and it is the only way
a question reaches the operator. Outgoing mail is checked (a question needs a class, one of `permissions`,
`policy`, `destructive` or `design`, a default and its required sections) and guarded against repeats. A reply is applied to the beads it answers: the answer is
noted, the ask is closed and the hold is lifted.

Read more for both: [messaging and law](components/messaging-and-law.md).

### The operator's cockpit

The cockpit is what the operator looks at and types into: a terminal layout with a session pane and an
ops pane. The session pane is attached to the Concierge, the operator's own
long-lived agent session, which supervises the harness on the operator's behalf and claims no beads. The
panes gather nothing themselves; the scheduler reads the system on three cadences and writes snapshot
files that the panes and a read-only web view draw. A value that could not be read is shown as unknown or
marked stale, never as zero.

Read more: [cockpit](components/cockpit.md).

## Rules

### Statutes and runbooks

A statute is a standing rule, one paragraph under a name `law-<slug>`. Statutes exist because sessions
forget: a rule the operator states once must be put in front of every later session at the moment it
applies. The statutes in force are part of every session's prompt, a hook shows the relevant ones before a
session runs a command that amounts to a decision, and outgoing mail and new beads are matched against
them.

A runbook is a structured procedure for a known failure (`SYMPTOM`, `CHECK`, `FIX`, and optionally a
`MATCH` rule and a `RUN` tool) under a name `sop-<slug>`. When an incident is raised, matching runbooks are
found, and one that declares a tool can be run before anyone is asked.

Read more: [messaging and law](components/messaging-and-law.md).

## Staying healthy

### Detection, incidents and remedies

Detectors are libraries, run by scheduler tasks, that watch the components that move work. A finding
passes through up to four stages. The detector observes and reduces what it checked to a status; a reading
that could not be taken is never treated as healthy. It debounces, so one bad sample acts on nothing. Where
the fault has a mechanical fix it applies a remedy once per occurrence and checks on the next pass whether
it worked. What remains is told to someone through a fixed sink:

| Sink | What it is |
|---|---|
| Incident | A bead, one per fault reference, claimed by the rune its labels name. |
| Alarm | A retained topic `alarm/<key>` that stands while the fault does. |
| Condition | A standing record, in the control store or on a `watch/<task>/<subject>` topic. |
| Mail | One message per episode, to the Concierge or the operator. |

The design aims at acting on a fault once, however many passes see it. Outside all of this stands a
watchdog, a small program on a timer that restarts the scheduler itself when it is absent or wedged.

Read more: [detection and repair](components/detection-and-repair.md), [runtime](components/runtime.md).

## Testing the loop itself

### The simulator

The simulator runs the harness's loop under virtual time: a millisecond counter that jumps from one event
to the next, so an hour of the loop costs only the work done in it. Every choice the simulator makes is
drawn from one seed, so a failing run can be repeated exactly. It exists because the loop's faults are
faults of ordering and timing across many tasks, which unit tests of single components do not reach.

It works because tasks are pure handlers whose effects can be replaced by doubles, and because programs
take their clock, randomness, processes and files through ports with real and simulated implementations.
A scenario runs the scheduler's real task table in one process with every effect a double, or plays its
decision of which runes to call, pass by pass.

Read more: [simulator](components/simulator.md), [foundations](components/foundations.md). To set up, run or
change the harness, continue with [install](install.md), [operating](operating.md) and
[development](development.md).
