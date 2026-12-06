# reconciler-engine

`reconciler-engine` is the shared logic of every reconciling pass in the harness. It holds the row engine
(`table`: one row per duty, each stepping a gap and judging the step) and the invariant engine beneath it: one raw reading
per invariant goes in, and a verdict with hysteresis comes out, so a gap must outlast a grace period before anything acts
on it. The crate observes nothing itself. Callers (`reconciler`, `reconciler-flow`, `incident`, `watchtower`, `sentinel` and
the scheduler) read the world and hand the result in.

## Interface

Library modules:

| Module | Entry points | Purpose |
|---|---|---|
| `core` | `RawStatus`, `HysteresisState`, `Verdict`, `step`, `record_remedy`, `last_remedy` | Hysteresis for one invariant. |
| `alert` | `should_alert`, `compose_alert`, `classify_escalation` | When a verdict wakes the Concierge, and what an operator escalation may be about. |
| `effect` | `kind_of`, `is_shadowed`, `PendingEffect`, `measure`, `append_event` | Remedy telemetry and effect measurement. |
| `io` | `load_state`, `save_state`, `append_status`, `load_alerted`, `save_alerted` | State files and the status time series. |
| `paths` | `main_health_tree`, `flow_state`, ... | File names under the run directory. |
| `holds` | `Kind`, `Hold`, `decide`, `sweep`, `Breaker`, `Env` | The hold sweep rule. |
| `mail` | `send`, `Message`, `FROM` | Mail to the Concierge through the mail library, in-process. |
| `table` | `Engine`, `Row`, `Parts`, `Incidents`, `Record` | The row engine: steps a gap, judges the step, and hands a gap its steps do not close to the incident intake. |
| `clock` | `Clock` | The wall clock, injected. |

Config keys read here: none directly; callers pass values in. The key the engine's rules refer to is
`SPIRA_RECONCILER_SHADOW_KINDS`, a whitespace-separated list of kinds whose remedies and steps are recorded
but not carried out. `*` names every kind.

## State it owns

The crate defines these formats; the callers decide when to write them.

| File or key | Format |
|---|---|
| `<run>/reconciler-flow-state.json`, `<run>/reconciler-flow-alerted.json` | The same two maps for flow invariants. |
| time series `reconciler-status`, `reconciler-remedy` | One row per verdict, and one per remedy event (`remedy`, `shadow`, `effect`, `no-effect`). |

## How it works

### The row engine

A row takes at most `SPIRA_RECONCILER_STEP_BUDGET` steps a pass; each is judged, and an ineffectual one doubles the
row's backoff. After `SPIRA_RECONCILER_INEFFECTUAL_HANDOFF` ineffectual steps in a row, or for a row that
declares no step (`Parts::no_step`) once its gap has stood `SPIRA_RECONCILER_GRACE_SECS`, the engine raises one incident on
the reference `reconciler:<row>` through its `Incidents` port. The body carries the row, unit, first seen, every
measurement kept and each step with its judgement. The row then takes no step while the gap stands and keeps
measuring; a refused raise is retried on the next pass. A gap that reads zero deletes the record, so a gap that
reopens raises on the same reference and the intake files a recurrence. The engine's only effects are the record
store and the incident intake: it sends no mail and raises no alarm. `incident::intake::ReconcilerIntake` is the
host's `Incidents`.

### The invariant engine

A caller reduces each thing it checks to a `RawStatus`: `Satisfied`, `Gap { desired, observed, since_hint }`,
`Unobservable { reason }` or `Deliberate { reason }`. `core::step(now, raw, grace_secs, prev)` is pure. A
satisfied or deliberate reading closes any open streak at once: one clean pass is enough. Any other reading
opens or continues a streak whose start is the reading's own `since_hint`, else the previous start, else
now. `Verdict.is_gap` becomes true only once the streak is at least `grace_secs` old. An unobservable
reading is never smoothed into satisfied; it follows the same streak rule as a gap.

The remedy ladder is one deterministic remedy per streak, then escalation. A caller that acts calls
`record_remedy`. If the next pass still finds a gap, `Verdict.remedy_failed` is true and the recorded
attempt is cleared, so the caller escalates instead of silently repeating. `effect::measure` judges the same
remedy by its metric: a drop counts as an effect at once, and no drop is called `NoEffect` only after
`max_passes` passes.

`alert::should_alert` identifies a streak by its `since`. A gap alerts once when it first crosses grace, not
on later passes, and a new streak alerts again. `classify_escalation` accepts exactly three classes for an
operator escalation, `permissions`, `policy` and `destructive`; anything else returns `None` and the caller
routes the matter to the Concierge.

### The hold sweep

`holds::sweep` visits every held bead once. `decide` acts per kind at a fixed threshold:

| Hold kind | Action | When |
|---|---|---|
| `Wait` | `lift-wait` (`decide` names it; the reconciler's `hold-lift` row takes it, the sweep does not) | the wait's recorded time has passed |
| `Wait` | `trip-breaker` | the bead has the configured number of no-progress exits inside the window |
| `Ask` | `raise-ask` | no question was delivered and the sweep has not acted in 24 h |
| `Ask` | `resurface-ask` | the newest delivered question is 24 h old and not yet resurfaced |
| `Poison` | `diagnose-poison` | the hold is 24 h old and not yet diagnosed |
| `Operator` | `remind-manual` | the hold is 72 h old, and again every 72 h |

The sweep never lifts an ask or a poison, nor a wait. A hold with no recorded start time gets no time-based action.

## How it fails

- State files that are missing or unparsable load as empty. A lost pending effect loses one measurement,
  never a remedy or an escalation.
- A failed push to the time series is dropped; no pass depends on it.
- `Breaker::new` refuses a zero claim count or window, and the sweep then reports each wait as skipped with
  `no-progress breaker unconfigured, wait not lifted`.

## How it is tested

Each pure module has a `tests.rs` beside it (`core`, `holds`, `table`) driven by hand-built states; no clock, file or socket is needed.
`holds` tests use an in-memory `Env`. `tests/no_fork_edges.rs` (feature `integration`) checks that no unmarked launch of
another harness program exists in the source.
