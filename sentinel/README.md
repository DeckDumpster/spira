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
| `pass_checks` | Stale ask holds, stack conflicts, starvation, blocked recomputation, open children of landed work, and the predicate that selects beads for reflection. |
| `pilgrimage` | Epic completion: an epic whose children are all closed is announced and closed. |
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
an express bead is ready. A priority-0 express bead that finds the fleet full preempts the youngest
reactive dwarf that is not a sweep.

**Pass checks.** Each check reads rows and returns findings; the task applies them. Stale leases are
identity files whose process is gone. Starvation is reported when at least 25 percent of a lane, and at
least three beads, are held. A stale ask hold is one whose question is closed. The epic check closes an
epic only when it has children, all are closed, and its subscribers were told.

**Reflection.** `reflect` builds a prompt from up to 25 recent failed beads and runs the judgement model
with a deny-list of tools and a 600-second cap. A line beginning `ESCALATE:` becomes a question to the
operator. A line beginning `CHECK:` is counted; one that recurs the configured number of times within the
configured days files a single bead, under a weekly cap.

**Fleet section.** `section` publishes how many dwarves are live against the ceiling and applies
reconciler intents that step `max_live_dwarves` up or down, one step at a time, with a keep-alive of 300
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
