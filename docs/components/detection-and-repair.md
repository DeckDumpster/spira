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

**1. Observe.** A detector reads the world and reduces each thing it checks to a status. The structural
detectors use the vocabulary of [reconciler-engine](../../reconciler-engine/README.md): satisfied, gap,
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
finding moves to stage 4. Kinds listed in `SPIRA_RECONCILER_SHADOW_KINDS` are observed and recorded but not
remedied.

**4. Tell someone.** There are four sinks, and which one a detector uses is fixed:

| Sink | What it is | Used by |
|---|---|---|
| Incident bead | A work item, one per reference, deduplicated by [incident](../../incident/README.md) | `reconciler` rows, and the gate and landing crates |
| Alarm topic | A retained value on `alarm/<key>`, standing while the condition is true | `watchtower` (every finding, through `incident`'s `alarm`), `heimdall`, `strand` for `unrostered` only (`alarm/strand/...`) |
| Condition | A record under `conditions/heimdall/<key>` in the control store | `heimdall` |
| Mail | One message per gap streak or episode | `strand` (every kind but `unrostered`), `watchd`, the alarms pass and heimdall's broker page to the operator |

An alarm raised through `incident` becomes a bead only when its reference already has a closed bead, so
that a recurrence gets an open owner.

Components also publish sections describing themselves in the schema
[desired-state](../../desired-state/README.md) defines. `watchtower` owns the `Host` section and `incident` owns
`Alarms`.

Three members sit at the edges of the flow. [census](../../census/README.md) reads the accumulated failure
facts and ranks the failure classes for the Mimir persona. [mimir-trigger](../../mimir-trigger/README.md)
decides when to file the bead that starts that persona's pass. [reclaim](../../reclaim/README.md) frees
disk on a fixed cadence regardless of any finding.

## Members

| Crate | What it does | Document |
|---|---|---|
| `reconciler-engine` | The row engine, hysteresis and alert rules, as a library | [README](../../reconciler-engine/README.md) |
| `reconciler` | One row per host duty, each taking one step or filing its gap as an incident; the hold sweep and reminders | [README](../../reconciler/README.md) |
| `reconciler-flow` | The backlog count and its series; judges nothing | [README](../../reconciler-flow/README.md) |
| `desired-state` | The desired-state composite and the section schemas | [README](../../desired-state/README.md) |
| `heimdall` | Judges whether the loop is running; conditions and alarm topics | [README](../../heimdall/README.md) |
| `czar-pass` | Refuses a Czar default that disables or relaxes a check (`--lint-default`); detects nothing | [README](../../czar-pass/README.md) |
| `strand` | Why work is not moving, per partition; dwarf liveness probes | [README](../../strand/README.md) |
| `watchtower` | The host sweep's readings, twelve host detectors raising alarms, the `Host` section | [README](../../watchtower/README.md) |
| `watchd` | Read cursors over watched logs; unread backlog becomes an operator ask | [README](../../watchd/README.md) |
| `incident` | One bead per reference, alarm topics, self-closing, operator pages | [README](../../incident/README.md) |
| `census` | Ranks failure classes; hides those with a remedy in flight | [README](../../census/README.md) |
| `mimir-trigger` | When a Mimir pass is due | [README](../../mimir-trigger/README.md) |
| `reclaim` | Safe removal of idle temp directories, cache trim, log capping | [README](../../reclaim/README.md) |
| `alert-routes` | Assembles the dashboards' one alert notification policy from each rule's route file. | — |
| `desired-state-pure` | The desired-state section model and write schema, with no I/O. | — |
| `incident-pure` | What `incident` decides with no I/O: pages, asks and publications. | — |
| `reconciler-pure` | What the reconciler's invariants judge: hysteresis, escalation classes and status rows. | — |
| `source-host` | Reads the host for the reconciler's host rows and runs the steps they take. | — |
| `source-reconciler` | Reads git, the forge and the broker for the reconciler's remaining rows. | — |
| `source-strand` | Publishes `strand`'s classification of live work and runs its escalations. | — |
| `source-tower` | Takes the pipeline sweep's readings for the scheduler. | — |
| `source-watchers` | Reads the watcher manifest and runs what the watcher deciders request. | — |
| `tower-readings` | What the pipeline sweep reads and each escalation's finding. | — |
| `watcher-pure` | What the watcher deciders and their source program share. | — |
| `watchtower-dues` | When the sweep's readings next change with no write. | — |

## Which detector owns which condition

Several conditions are seen by more than one crate. The table says, for the shipped configuration, which
detector acts and what every other observer does. Four words mark an observer that does not act:

| Word | Meaning |
|---|---|
| shadow | The detector runs and logs what it would do; a shadow-list key holds the action back. |
| unfed | The rule exists and runs, but no producer supplies its input, so it never fires. |
| uncalled | The code exists and nothing in the harness invokes it. |
| reports | The detector shows or classifies the condition for a reader and raises nothing of its own. |

| Condition | Acts | Other observers |
|---|---|---|
| A declared unit is down or disabled | `reconciler` `units`: enable or restart; a gap its step does not close becomes an incident. `watchtower` sweep: alarm `incident:failed-unit-<unit>` once per failure. `watchtower` conditions `failing-units`, `oom-restarts`: alarms | `watchd` unit health: unfed (the shipped manifest has no unit rows). `incident systemd`: a manual door |
| Disk below its floor | `reconciler` `disk`: reap and prune. alert rules `spira-root-disk-filling`, `spira-build-pool-disk-filling`. `reclaim`: frees space on a timer whatever the level | `watchtower` sweep: reports |
| Ready work with too few dwarves | `reconciler` `fleet`: asks the call pass to run. `strand` `starved`: operator mail after its grace. `watchtower` sweep: alarm `incident:idle-while-ready:<rune>` | `strand` `fleet-saturated`: reports |
| Landing loop stalled or deadlocked | `watchtower` `throttle`: stamps the throttle (the stall itself is a Grafana rule); its sweep raises alarms for batches stranded or open too long. | none |
| Queue lock held too long | `reconciler` `queue-lock-age`: incident after grace. `watchtower` `lock-holders`: alarm naming each held lock from its locker's record | none |
| CI job queued with no runner | decider `queue-stranded-runs`: re-runs the workflow; a job's queued delivery arms a deadline `SPIRA_STRANDED_RUNNER_MIN_AGE` after it, which a started or completed delivery disarms, and it reads the forge at no other time | none |
| Base ref red | decider `main-health`: runs the lint and lifecycle fences on the landing ref and files an incident for a red one. `heimdall` `gate-red-streak/<repo>`: condition and alarm when several beads fail at one line. The gate and landing crates file the round-red incident themselves | none |
| Gate producing no verdicts | `heimdall` `gate-noverdict-streak/<repo>`: condition and alarm. `watchtower` sweep: alarm for a silent gate | none |
| Gates building cold | `heimdall` `gate-cold-streak/<repo>`: condition and alarm | none |
| Sentinel not running | `heimdall` `sentinel-stale`: condition and alarm. `strand` `<task>-silent`: operator mail | none |
| Work held by a dead dwarf | `reconciler` `lc-orphans`: requeue | `watchtower` `lapsed`: reports in the sweep. `strand`: reports the partition |
| Slow store reads | alert rules `spira-lc-slow-statement`, `spira-lc-connect-slow`, `spira-lc-requests-over-limit` | none |
| Release not current | `watchtower` `release-skew` and condition `release-currency`: alarms. `reconciler` `release`: incident when the production checkout is off the activated release | none |
| A container, volume or user unit left by an ended session | `testenv session-reap` at the session's end; `watchtower` `session-leftover`: the runbook's command for a container, then an alarm per object still standing, naming its bead and session | `sop-alarm-session-leftover-container` |
| Czar outcome not holding | `watchtower` `czar-outcome`: alarm | none |
| Scheduler not running | outside this group; see [runtime](runtime.md) | none |
| Broker down | `heimdall` `broker-down`: condition and one operator mail | none |
| Unread actionable log lines | `watchd notify`: operator mail | none |
| A hold nobody is acting on | `reconciler` hold sweep | none |

Where two detectors both act on one condition, the reader gets two signals: for a failed unit a Concierge
mail and an alarm, for a held queue lock the same pair, for slow reads two alarms under different
references. Nothing reconciles them.

The standalone programs of this group (`strand`, `mimir-trigger`) repeat passes the scheduler already runs
from the libraries.

## Contracts with other groups

- **Runtime.** The scheduler hosts every pass here as a task and carries each one's state in its journal.
  A detector's library must be pure in its decision step and name its effects; see
  [runtime](runtime.md) and [runtime tasks](runtime-tasks.md). The halt and drain stamps in the run
  directory stop remedies group-wide: the reconciler skips, the sentinel runs only
  `watchtower`'s load fence, and `heimdall` stops judging the sentinel.
- **Stores.** Conditions, sections, the reconciler lock and incident intake rows all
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
  `heimdall` reads gate rows and the landing log but writes to neither. See
  [gates and tests](gates-and-tests.md) and [rounds and landing](rounds-and-landing.md).
- **Messaging.** Alarm topics are retained values on the broker, and mail to the Concierge and operator goes
  through the mail library in-process. `incident`'s fallback page writes the mailbox directory directly, so
  a page does not depend on the mail library being healthy. See [messaging and law](messaging-and-law.md).
- **Configuration.** Every threshold named in the member documents is a registered key; the shadow list
  `SPIRA_RECONCILER_SHADOW_KINDS` switches between observing and
  acting. See
  [configuration and releases](configuration-and-releases.md).
- **Cockpit.** The cockpit shows `strand`'s report, the sweep and standing alarms; it reads and never
  writes them. See [cockpit](cockpit.md).
