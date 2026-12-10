# sentinel

`sentinel` is a library of the periodic judgements the scheduler makes about the bead graph and the dwarf
fleet: which runes to start dwarves for on this pass, which leases have gone stale, which epics are
complete, and which recurring failures deserve a question to the operator. It exists so that these
decisions are pure functions over a snapshot, testable without a store, while the scheduler's tasks do the
reading and the starting. It builds no program. The `spira-runtime` tasks `sentinel_call` and
`sentinel_pass` call it; it calls `spira-claim` (re-exported as `claim`), `dwarf::capacity`, `hel` and the
mail library in-process.

## Interface

Library modules:

| Module | What it provides |
|---|---|
| `plan` | The call planner: `plan(&CallWorld) -> CallPlan`, plus `ck7_pool`, `ck7_throttled`, `parse_cache`, `render_cache`. |
| `checks` | Stale identity leases and store consistency; beads waiting in a queue. |
| `pass_checks` | Stale ask holds and landed red trackers. |
| `pilgrimage` | What an epic's close tells its subscribers: the reason, the note on a held-open epic, and where an address delivers. |
| `reflect` | The reflection pass: a model judges recent failures and names escalations or recurring checks. |
| `section` | The dwarf-fleet section of the desired-state document and the applier that steps the fleet ceiling. |
| `tower` | The watchtower detectors, run in-process. |
| `ask`, `edge`, `model` | Sending a question by mail, strand and incident edges, and parsers for bead and lifecycle rows. |

Config keys read (by the planner's inputs and the checks): `SPIRA_MAX_DWARVES`, the resource-class limits,
the queue throttle flag and its override, `SPIRA_EPIC_LABELS`, `SPIRA_REFLECT_RECUR_HITS`, `SPIRA_REFLECT_RECUR_DAYS`
and the scope label. The planner's fill cap defaults to 4 starts per rune per pass.

## State it owns

The dwarf-fleet section of the desired-state document (status and the `max_live_dwarves` ceiling), written
with a revision compare. Nothing on disk of its own; the scheduler task that calls the planner owns the
ready-count cache.

## How it works

**Call planner.** `plan` takes a snapshot (`CallWorld`: world flags, capacity pause, live dwarves by rune,
ready counts by rune, rune properties, class limits, throttle) and returns the list of runes to start, an
optional dwarf to preempt, and log lines. It first applies whole-pass gates, any of which returns an empty
plan with a reason: the world is halted, the world is draining, the running release differs from the
activated one, or the capacity pause is set or unreadable.

Runes come in two kinds. A reactive rune (`RUNE_REACTIVE=1`) responds to an event and is called first,
outside the pool; it yields only when it uses a bounded resource class and an urgent bead is waiting for
that class. A task rune draws from the pool, whose size is the smaller of the room left under the fleet
ceiling and the room left in its resource class. For each task rune the planner calls repeatedly until a
refusal or the fill cap. Refusals: the fleet is full; the last slot is kept for a non-elastic rune with
ready work; the ready count could not be read (reported as a claim error, never as zero); the class is at
its limit; the rune is at its own cap (one for single-flight, one per ready bead otherwise).

When the landing queue is throttled the pool is zero, or exactly one start restricted to express work when
an express bead is ready; an express check that could not be read starts nobody and is reported as a claim
error. A priority-0 express bead that finds the fleet full preempts the youngest
reactive dwarf that is not a sweep.

**Pass checks.** Each check reads the pass's one snapshot of bead rows and lifecycle rows and returns
findings; the task applies them. A bead's state is always its lifecycle row's; the content store's status
is read only for beads that have no row (epics, asks). Every decision fails closed: a ready count that
could not be read is unknown, never zero, and no check fires on it.

| Check | Finding |
|---|---|
| Stale leases (`checks::stale_leases`) | A WORKING row without a `wait` hold whose lease expired more than the grace ago, or expired at all while its holder is not alive, or whose holder's session is provably gone. The task sends a holder-dead event. |
| Consistency (`deciders/inconsistent-rows`) | A WORKING row with no holder, or a row in OPEN, READY, REWORK or a terminal state with a holder still set. SUBMITTED, CERTIFIED and IN_DELIVERY keep the holder on purpose. Reported only. Decided by its own decider; not a check of this pass. |
| Queue waiters (`checks::decide`) | A ready bead with a `blocks` edge onto a CERTIFIED or IN_DELIVERY bead is marked as waiting; the mark is removed when that no longer holds, and from any marked bead absent from the ready set. |
| Stale ask holds (`pass_checks::stale_ask_holds`) | An ask hold to withdraw: one placed for a repository missing from the map, once the repository resolves; a `rapid-recur:` hold older than the grace; any other ask hold older than the grace with no open ask left (no ask label, no open ask tagged `work-bead:<id>`, no open ask among its dependencies). |
| Starvation (`deciders/queue-starved`) | Held READY rows number at least three and more than 25 percent of all READY rows. Rows under a manual hold inside its review-by time are left out. Decided by its own decider; not a check of this pass. |
| Doomed stacks (`deciders/doomed-stop`) | A WORKING row stacked on a prerequisite's current tip while that prerequisite is known red. Decided by its own decider; not a check of this pass. |
| Stale stack conflicts (`deciders/queue-starved`) | A READY or REWORK bead depending on a CERTIFIED or IN_DELIVERY prerequisite whose conflict marker is old enough and still names that prerequisite's tip. Decided by its own decider; not a check of this pass. |
| Blocked recomputation (`deciders/recompute-blocked`) | The plan is starved: zero ready, nothing in progress, work still open. Decided by its own decider; not a check of this pass. |
| Open children (`deciders/open-children`) | A label change: added to a claimable bead that has an open child and no work of its own, removed once every child is closed. A child labelled as split from its parent does not count, or the parent would never be claimed. An empty label disables the check.  Decided by its own decider; not a check of this pass. |
| Landed red trackers (`pass_checks::landed_red_trackers`) | A tracker bead whose every `blocks` dependency is LANDED, to be closed with no code change. |

**Epics.** `deciders/pilgrimage-close` lists each open epic carrying the configured labels with its children (by the
`parent` field or a parent-child edge). A child with a row is closed when the row is terminal; a child
without a row counts as closed only when it is not a work bead. A complete epic (it has children and all
are closed) that has not been announced is deferred while a child's branch is still unlanded; otherwise
its subscribers are notified and it is marked and closed. If a subscriber cannot be reached the epic is
left open with a note and the next pass retries. An announced epic that gains an open child has its marker
cleared.

**Reflection.** Reflection is the fallback for a stall no deterministic check explains.
`deciders/reflect-judge` says yes only when the plan has zero ready beads, none in progress, some open,
and nothing moved in the graph this pass, and at most once per cooldown period; an unknown ready count is
never judged. The task does not count as open a bead under a manual hold inside its review-by time. It keys on movement in the graph, not on whether the pass wrote anything, so a futile write
cannot mute it. `reflect::run` then builds a prompt from the content of up to 25 open plan beads and the
live held rows (at most 40) and runs the judgement model with a deny-list of tools and a 600-second cap.
A line beginning `ESCALATE:` becomes a question to the operator, with the proposed check as its default.
A line beginning `CHECK:` is appended to the ledger `SPIRA_REFLECT_LEDGER`; one that recurs
`SPIRA_REFLECT_RECUR_HITS` times within `SPIRA_REFLECT_RECUR_DAYS` files a single bead, at most
`SPIRA_REFLECT_RECUR_WEEKLY_CAP` per week.

**Fleet section.** `section` publishes how many dwarves are live against the ceiling, with a keep-alive of 300
seconds so an unchanged section is still refreshed.

## How it fails

| Trigger | Result | Clears with |
|---|---|---|
| World halted or draining | Empty plan; log line naming the flag | Starting the world. |
| Release skew | Empty plan: `RELEASE SKEW — …; not spawning successors` | The scheduler restarting on the active release. |
| Capacity pause set or unreadable | Empty plan (fails closed) | The pause expiring or a successful probe. |
| Ready count unreadable for a rune | That rune is not called: `CLAIM-ERROR … not counted as zero` | The store answering. |
| Urgent read unanswered | Reactive runes on a bounded class yield | The store answering. |
| Reflection session times out or prints nothing parseable | No escalation, no bead; logged | The next pass. |
| Section revision moved under the write | `Err`; the next pass measures again | The next pass. |

## How it is tested

Unit tests sit in each module and are pure: the planner is tested over hand-built `CallWorld` snapshots,
the checks over literal rows, reflection over canned model output. `coverage-scope.toml` names the
`section.rs` functions whose branches must each be taken by a test. The simulator runs the same planner
against its own world to check fleet behaviour under load. Not covered here: the store reads, which belong
to the scheduler tasks.

See also [the group document](../docs/components/dwarves-and-work.md).
