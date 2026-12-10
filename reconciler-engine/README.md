# reconciler-engine

`reconciler-engine` is the shared logic of every reconciling pass in the harness: the invariant engine, where one raw
reading per invariant goes in and a verdict with hysteresis comes out, so a gap must outlast a grace period before
anything acts on it. Each duty runs as its own decider on the scheduler and takes its hysteresis from here. The crate
observes nothing itself. Callers (`reconciler`, `reconciler-flow`, `incident`, `watchtower`, `sentinel` and the
scheduler) read the world and hand the result in.

## Interface

Library modules:

| Module | Entry points | Purpose |
|---|---|---|
| `core` | `RawStatus`, `HysteresisState`, `Verdict`, `step`, `record_remedy`, `last_remedy` | Hysteresis for one invariant. |
| `alert` | `should_alert`, `compose_alert`, `classify_escalation` | When a verdict wakes the Concierge, and what an operator escalation may be about. |
| `effect` | `kind_of`, `is_shadowed`, `PendingEffect`, `measure`, `append_event` | Remedy telemetry and effect measurement. |
| `io` | `load_state`, `save_state`, `append_status`, `load_alerted`, `save_alerted` | State files and the status time series. |
| `paths` | `main_health_tree`, `flow_state`, ... | File names under the run directory. |
| `mail` | `send`, `Message`, `FROM` | Mail to the Concierge through the mail library, in-process. |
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

## How it fails

- State files that are missing or unparsable load as empty. A lost pending effect loses one measurement,
  never a remedy or an escalation.
- A failed push to the time series is dropped; no pass depends on it.

## How it is tested

Each pure module has a `tests.rs` beside it (`core`) driven by hand-built states; no clock, file or socket is needed.
`tests/no_fork_edges.rs` (feature `integration`) checks that no unmarked launch of
another harness program exists in the source.
another harness program exists in the source.
