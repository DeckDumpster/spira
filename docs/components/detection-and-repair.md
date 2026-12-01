# Detection and repair

This group is everything that notices the work loop is not healthy and turns that into one of three things:
a deterministic remedy, an incident bead for a persona to work, or an alert to the Concierge or the
operator. None of these crates moves work forward. They watch the components that do, and they are built so
that a fault is acted on once: a gap must outlast a grace period, a remedy runs once per occurrence, and a
finding raised every pass becomes one bead, one alarm or one mail.

Almost all of it runs inside the scheduler. Each detector is a library whose pure decision functions a
scheduler task calls with readings it gathered; the tasks are described in
[runtime tasks](runtime-tasks.md). Several crates also keep a program that runs the same pass from a shell.

## The main flow

A finding passes through up to four stages.

**1. Observe.** A detector reads the world and reduces each thing it checks to a status. The structural and
flow detectors use the vocabulary of [reconciler-engine](../../reconciler-engine/README.md): satisfied, gap,
unobservable or deliberate. A reading that could not be taken is never treated as healthy; every detector
in the group follows that rule, whether it calls the result unobservable, unknown or `?`.

**2. Debounce.** One bad sample acts on nothing. The reconciler family uses the engine's hysteresis: a gap
is acted on only after it has stood for a grace period, and one clean pass closes it.
[heimdall](../../heimdall/README.md) counts consecutive passes instead: a cause must be seen on two passes
to raise and unseen on two to clear. [strand](../../strand/README.md) keeps an episode per stranded
partition with a grace period. [watchtower](../../watchtower/README.md)'s standing conditions are raised once
they have stood for a per-condition sustain period and cleared on the first reading without them.

**3. Remedy.** Where a fault has a mechanical fix, the detector applies it once per occurrence and checks
on the next pass whether it worked. A remedy that did not close the gap is never repeated silently; the
finding moves to stage 4. Kinds listed in `SPIRA_RECONCILER_SHADOW_KINDS`, and
[czar-pass](../../czar-pass/README.md) classes whose stage is not `act`, are observed and recorded but not
remedied. As shipped, the shadow list holds the goodput sections `Lifecycle` and `Alarms`, and every
`czar-pass` class is in shadow.

**4. Tell someone.** There are four sinks, and which one a detector uses is fixed:

| Sink | What it is | Used by |
|---|---|---|
| Incident bead | A work item, one per reference, deduplicated by [incident](../../incident/README.md) | `refusal-watch`, `czar-pass` when a class is in `act`, and the gate and landing crates |
| Alarm topic | A retained value on `alarm/<key>`, standing while the condition is true | `watchtower` (every finding, through `incident`'s `alarm`), `heimdall`, `strand` for `unrostered` only (`alarm/strand/...`) |
| Condition | A record under `conditions/heimdall/<key>` in the control store | `heimdall` |
| Mail | One message per gap streak or episode | `reconciler` and `reconciler-flow` to the Concierge; `strand` (every kind but `unrostered`), `watchd`, the alarms pass and heimdall's broker page to the operator |

An alarm raised through `incident` becomes a bead only when its reference already has a closed bead, so
that a recurrence gets an open owner.

Beside this event-driven flow runs the goodput loop, a second control loop over the same host. Components
publish sections describing themselves in the schema [desired-state](../../desired-state/README.md) defines.
Once a minute a pass in `reconciler-engine` ranks the sections' gaps by estimated cost in landed beads and
writes at most one intent per gap for the section's owner to apply. `watchtower` owns the `Host` section and
`incident` owns `Alarms`; the alarms pass in `incident` pages the operator when the top gap has no lever
left, and watches the goodput pass itself with a dead-man.

Three members sit at the edges of the flow. [census](../../census/README.md) reads the accumulated failure
facts and ranks the failure classes for the Mimir persona. [mimir-trigger](../../mimir-trigger/README.md)
decides when to file the bead that starts that persona's pass. [reclaim](../../reclaim/README.md) frees
disk on a fixed cadence regardless of any finding.

## Members

| Crate | What it does | Document |
|---|---|---|
| `reconciler-engine` | Hysteresis, alert rules, the hold sweep and the goodput loop, as a library | [README](../../reconciler-engine/README.md) |
| `reconciler` | Fourteen structural invariants with one remedy each; hosts the hold sweep | [README](../../reconciler/README.md) |
| `reconciler-flow` | Flow invariants: backlog, velocity, dwell, rework, round health | [README](../../reconciler-flow/README.md) |
| `reconciler-alert` | The engine's alert rules as a program; no caller in the harness | [README](../../reconciler-alert/README.md) |
| `desired-state` | The desired-state composite and the section and intent schemas | [README](../../desired-state/README.md) |
| `heimdall` | Judges whether the loop is running; conditions and alarm topics | [README](../../heimdall/README.md) |
| `czar-pass` | Landing queue conditions; remedy, then an incident for the Czar; all shadow as shipped | [README](../../czar-pass/README.md) |
| `strand` | Why work is not moving, per partition; dwarf liveness probes | [README](../../strand/README.md) |
| `watchtower` | The Ops sweep, twelve host detectors raising alarms, the `Host` section | [README](../../watchtower/README.md) |
| `perf-watch` | Times read commands end to end against a budget | [README](../../perf-watch/README.md) |
| `refusal-watch` | Repeated refused lifecycle events become incidents | [README](../../refusal-watch/README.md) |
| `watchd` | Read cursors over watched logs; unread backlog becomes an operator ask | [README](../../watchd/README.md) |
| `incident` | One bead per reference, alarm topics, self-closing, operator pages | [README](../../incident/README.md) |
| `census` | Ranks failure classes; hides those with a remedy in flight | [README](../../census/README.md) |
| `mimir-trigger` | When a Mimir pass is due | [README](../../mimir-trigger/README.md) |
| `reclaim` | Safe removal of idle temp directories, cache trim, log capping | [README](../../reclaim/README.md) |

## Which detector owns which condition

Several conditions are seen by more than one crate. The table says, for the shipped configuration, which
detector acts and what every other observer does. Four words mark an observer that does not act:

| Word | Meaning |
|---|---|
| shadow | The detector runs and logs what it would do; a stage or shadow-list key holds the action back. |
| unfed | The rule exists and runs, but no producer supplies its input, so it never fires. |
| uncalled | The code exists and nothing in the harness invokes it. |
| reports | The detector shows or classifies the condition for a reader and raises nothing of its own. |

| Condition | Acts | Other observers |
|---|---|---|
| A declared unit is down or disabled | `reconciler` `units*`: enable or restart, then mail the Concierge. `watchtower` sweep: alarm `incident:failed-unit-<unit>` once per failure. `watchtower` conditions `failing-units`, `oom-restarts`: alarms | `heimdall` `restart-loop:<unit>`: unfed (no restart counts are supplied). `watchd` unit health: unfed (the shipped manifest has no unit rows). `incident systemd`: a manual door |
| Disk below its floor | `reconciler` `disk:<path>`: reap and prune; when the `Host` section is armed this kind is shadowed and the goodput loop's reap step acts instead. `watchtower` condition `disk-room`: alarm. `reclaim`: frees space on a timer whatever the level | `watchtower` sweep: reports |
| Ready work with too few dwarves | `reconciler` `fleet:<labels>`: asks the call pass to run; when `DwarfFleet` is armed this kind is shadowed and the goodput loop steps the ceiling. `strand` `starved`: operator mail after its grace. `reconciler-flow` `flow:idle-capacity`: Concierge mail. `watchtower` sweep: alarm `incident:idle-while-ready:<rune>` | `strand` `fleet-saturated`: reports |
| Landing loop stalled or deadlocked | `watchtower` `throttle`: stamps the throttle and raises a stall alarm; its sweep raises alarms for batches stranded or open too long. `reconciler-flow` `flow:velocity:queue`: Concierge mail | `czar-pass` `loop-stalled`, `deadlock`, `pool-idle`: shadow |
| Queue lock held too long | `reconciler` `queue-lock-age`: Concierge mail. `watchtower` `lock-holders`: alarm naming the process | none |
| CI job queued with no runner | `reconciler` `queue-stranded-runs`: re-runs the workflow | `czar-pass` `ci-stalled:<repo>`: shadow |
| Base ref red | `reconciler` `main-health`: runs the lint and lifecycle fences on the landing ref and mails the Concierge. `heimdall` `gate-red-streak/<repo>`: condition and alarm when several beads fail at one line. The gate and landing crates file the round-red incident themselves | `czar-pass` `base-red:<repo>` and `ci-red:<repo>`: shadow |
| Gate producing no verdicts | `heimdall` `gate-noverdict-streak/<repo>`: condition and alarm. `watchtower` sweep: alarm for a silent or slow gate | none |
| Sentinel not running | `heimdall` `sentinel-stale`: condition and alarm. `strand` `<task>-silent`: operator mail. `reconciler-flow` `flow:sentinel-overrun`: Concierge mail on pass duration | none |
| Work held by a dead dwarf | `reconciler` `lc-orphans`: requeue | `watchtower` `lapsed`: reports in the sweep. `strand`: reports the partition. `heimdall` `lease-unreclaimed`: unfed |
| Slow store reads | `perf-watch`: alarm per probe over budget. `watchtower` `slow-query`: alarm from the server's slow log | none |
| Release not current | `watchtower` `release-skew` and condition `release-currency`: alarms. `reconciler` `release`: Concierge mail when the production checkout is off the activated release | none |
| Reconciler not running | nothing | `czar-pass` `reconciler-stale`: shadow |
| Queue attribution or ranking failed | nothing | `czar-pass` `attribution-failed`, `sort-failed`: shadow |
| Czar outcome not holding | `watchtower` `czar-outcome`: alarm | none |
| Goodput pass not running | `incident` alarms pass, dead-man: operator page | none |
| Goodput gaps in `Lifecycle` and `Alarms` | nothing: both sections are on the shadow list, so a step is planned and recorded and no intent is written | none |
| Scheduler not running | outside this group; see [runtime](runtime.md) | none |
| Broker down | `heimdall` `broker-down`: condition and one operator mail | none |
| Repeated refused events | `refusal-watch`: incident bead | none |
| Unread actionable log lines | `watchd notify`: operator mail | none |
| A hold nobody is acting on | `reconciler` hold sweep | none |

Where two detectors both act on one condition, the reader gets two signals: for a failed unit a Concierge
mail and an alarm, for a held queue lock the same pair, for slow reads two alarms under different
references. Nothing reconciles them.

Two pieces of logic exist twice. The mail that reports a reconciler gap is composed in `reconciler` and
again in `reconciler-alert`, both from `reconciler_engine::alert`; `reconciler-alert` is uncalled. And the
moot-sweep of operator asks exists in `watchtower`'s sweep module while the scheduler runs its own task for
the same purpose. The standalone programs of this group (`czar-pass`, `watchtower`, `strand`, `perf-watch`,
`refusal-watch`, `mimir-trigger`) repeat passes the scheduler already runs from the libraries.

## Contracts with other groups

- **Runtime.** The scheduler hosts every pass here as a task and carries each one's state in its journal.
  A detector's library must be pure in its decision step and name its effects; see
  [runtime](runtime.md) and [runtime tasks](runtime-tasks.md). The halt and drain stamps in the run
  directory stop remedies group-wide: the reconciler and `czar-pass` skip, the sentinel runs only
  `watchtower`'s load fence, and `heimdall` stops judging the sentinel.
- **Stores.** Conditions, sections, intents, the reconciler lock, pass records and incident intake rows all
  live in the control store, whose server `spira-lc` enforces the schemas `desired-state` defines and refuses writes whose
  lock token has expired. See [stores](stores.md). Time-series rows (`reconciler-status`,
  `reconciler-remedy`, `bead-stage`, `backlog`) are read and written through the telemetry layer in
  [foundations](foundations.md).
- **Lifecycle.** Remedies that touch beads go through lifecycle verbs, never around them: requeueing
  orphans, recording a landed batch, lifting a wait. See [lifecycle](lifecycle.md).
- **Dwarves and work.** `strand`'s lease probes are the definition of a live dwarf for the sentinel, the
  dwarf itself and the cockpit; `strand closereason` is shared with the dwarf's close fence. Incident beads
  enter the same queue as any other work and are claimed by the rune their labels name. See
  [dwarves and work](dwarves-and-work.md).
- **Gates and rounds.** The gate and landing crates file their own incidents through `incident`;
  `heimdall` and `czar-pass` read gate rows and the landing log but write to neither. See
  [gates and tests](gates-and-tests.md) and [rounds and landing](rounds-and-landing.md).
- **Messaging.** Alarm topics are retained values on the broker, and mail to the Concierge and operator goes
  through the mail library in-process. `incident`'s fallback page writes the mailbox directory directly, so
  a page does not depend on the mail library being healthy. See [messaging and law](messaging-and-law.md).
- **Configuration.** Every threshold named in the member documents is a registered key; the shadow list
  `SPIRA_RECONCILER_SHADOW_KINDS` and the `SPIRA_CZAR_STAGE_<CLASS>` keys switch between observing and
  acting. See
  [configuration and releases](configuration-and-releases.md).
- **Cockpit.** The cockpit shows `strand`'s report, the sweep and standing alarms; it reads and never
  writes them. See [cockpit](cockpit.md).
