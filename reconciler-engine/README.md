# reconciler-engine

`reconciler-engine` is the shared logic of every reconciling pass in the harness. It holds two engines. The
first is the invariant engine: one raw reading per invariant goes in, and a verdict with hysteresis comes
out, so a gap must outlast a grace period before anything acts on it. The second is the goodput loop: it
assembles the sections components publish, ranks their gaps by estimated cost in landed beads per day, and
selects at most one corrective step per gap. The crate observes nothing itself. Callers (`reconciler`,
`reconciler-flow`, `incident`, `watchtower`, `sentinel`, `groomer`,
`round-vm`, `spira-lc` and the scheduler) read the world and hand the result in.

## Interface

Library modules:

| Module | Entry points | Purpose |
|---|---|---|
| `core` | `RawStatus`, `HysteresisState`, `Verdict`, `step`, `record_remedy`, `last_remedy` | Hysteresis for one invariant. |
| `alert` | `should_alert`, `compose_alert`, `classify_escalation` | When a verdict wakes the Concierge, and what an operator escalation may be about. |
| `effect` | `kind_of`, `is_shadowed`, `PendingEffect`, `measure`, `append_event` | Remedy telemetry and effect measurement. |
| `io` | `load_state`, `save_state`, `append_status`, `load_alerted`, `save_alerted` | State files and the status time series. |
| `paths` | `state`, `effect_state`, `alerted`, `pass_stamp`, ... | File names under the run directory. |
| `holds` | `Kind`, `Hold`, `decide`, `sweep`, `Breaker`, `Env` | The hold sweep rule. |
| `mail` | `send`, `Message`, `FROM` | Mail to the Concierge through the mail library, in-process. |
| `assemble` | `Snapshot`, `assemble`, `Assembled` | One store snapshot into current and desired documents. |
| `causal_map` | `CausalMap` | One static weight per section kind. |
| `flow` | `Flow` | The graph of what each section consumes and produces. |
| `rank` | `rank`, `Ranking`, `RankedGap` | Gaps ordered by weight times distance. |
| `select` | `select`, `Plan`, `Planned`, `Refusal` | At most one step per gap. |
| `goodput_pass` | `run`, `legs`, `Lc`, `Socket`, `PassConfig` | One pass of the goodput loop. |
| `pass_record` | `PassRecord`, `Mode`, `history_key` | What a pass writes about itself. |
| `arm` | `arm_check`, `armed_list`, `disarmed_list`, `REPLACES` | The preconditions and list for arming a section kind. |
| `table` | `Engine`, `Row`, `Parts`, `Incidents`, `Record` | The row engine: steps a gap, judges the step, and hands a gap its steps do not close to the incident intake. |
| `clock` | `Clock` | The wall clock, injected. |

Config keys read here: none directly; callers pass values in. The key the engine's rules refer to is
`SPIRA_RECONCILER_SHADOW_KINDS`, a whitespace-separated list of kinds whose remedies and steps are recorded
but not carried out. `*` names every kind.

## State it owns

The crate defines these formats; the callers decide when to write them.

| File or key | Format |
|---|---|
| `<run>/reconciler-state.json` | JSON map from invariant key to `HysteresisState` (`since`, `remedy_attempted_at`, `remedy_desc`). |
| `<run>/reconciler-effects.json` | JSON map from invariant key to a pending remedy awaiting judgement. |
| `<run>/reconciler-alerted.json` | JSON map from invariant key to the `since` of the streak last alerted. |
| `<run>/reconciler-holds.json` | When the hold sweep last ran and when it last acted on each hold. |
| `<run>/reconciler-flow-state.json`, `<run>/reconciler-flow-alerted.json` | The same two maps for flow invariants. |
| `<run>/reconciler-pass.stamp` | Epoch seconds of the last structural pass. |
| time series `reconciler-status`, `reconciler-remedy` | One row per verdict, and one per remedy event (`remedy`, `shadow`, `effect`, `no-effect`). |
| store key `telemetry/reconciler/pass` and `telemetry/reconciler/passes/<n>` | The latest goodput pass record, and each record kept for a day. |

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

### The goodput loop

`goodput_pass::run` is one pass: take the `reconciler` lock in the store, read one section snapshot,
assemble, rank, read back every intent, select, write the chosen intents, write the pass record, release the
lock. `legs` exposes the same pass split at its writes so a scheduler can run each as a separate effect.
Every write carries the lock's token, so a pass whose lock expired is refused by the store.

`assemble` produces the current and desired documents from one snapshot at one revision, with each section's
freshness and whether it has caught up with its spec. `rank` scores each section as weight times distance,
where the weight comes from the causal map (`reconciler/causal-map.toml`) and the distance from the
section's own expression. A section the pass cannot see ranks as its own gap with distance 1.0. The
top-ranked open gap is the binding condition.

`select` proposes at most one step per gap. It first reads every existing intent back: one in flight holds
its neighbourhood in the flow graph, a judged one feeds back-off, an unacknowledged one marks its owner. A
candidate action must address an open condition, and is refused with a stable code when its inputs do not
check out:

| Code | Meaning |
|---|---|
| `stale-input` | the target section is not fresh |
| `not-caught-up` | the section has not observed its current spec |
| `back-off` | an earlier attempt failed; the wait doubles per failure up to a day |
| `in-flight` | another intent holds this neighbourhood |
| `upstream-absent`, `upstream-stale`, `upstream-gapped` | a capacity raise whose input has no producer, a stale one, or one with an open gap |
| `no-andon`, `andon-pulled`, `stopping` | destructive steps and stops belong to the andon cord |
| `knob-absent`, `knob-not-numeric`, `moves-unreadable` | the value to step from cannot be read |

A selected step whose kind is shadowed, or planned while the world is halted, is recorded as a would-step
and not written. An open gap whose conditions no action addresses is recorded as `no_lever`; a gap whose
every action is in back-off is `exhausted`. The engine pages no one: the alarms pass in `incident` reads the
record and decides who is told.

`arm::arm_check` answers whether a section kind may leave the shadow list. It checks that the kind's
sections are fresh, that the dead-man and heartbeat readings in the `Alarms` section are good, and that
retained shadow passes show would-be steps to review. `REPLACES` maps each section kind to the older check
kinds that go onto the shadow list in the same write (`DwarfFleet` replaces `fleet`, `Host` replaces `disk`),
so no condition has two actuators.

## How it fails

- Lock held by another pass: `run` returns `Outcome::Standby` after writing a standby record naming the
  holder.
- Lock or snapshot unreadable, or the pass record or release not committed: `run` returns `Err` with the
  store's answer. The lock release is attempted on every path that read a token.
- Deadline reached mid-pass: no further write is made; the record names the steps written and
  `deadline_hit` is set.
- A non-JSON store answer is a `cannot_tell` value, never treated as empty.
- A snapshot missing a required field is refused, so a short answer cannot renumber passes from 1.
- State files that are missing or unparsable load as empty. A lost pending effect loses one measurement,
  never a remedy or an escalation.
- A failed push to the time series is dropped; no pass depends on it.
- `Breaker::new` refuses a zero claim count or window, and the sweep then reports each wait as skipped with
  `no-progress breaker unconfigured, wait not lifted`.

## How it is tested

Each pure module has a `tests.rs` beside it (`core`, `arm`, `assemble`, `causal_map`, `flow`, `holds`,
`rank`, `select`) driven by hand-built states, snapshots and intents; no clock, file or socket is needed.
`holds` tests use an in-memory `Env`. `goodput_pass` is exercised through a recording `Lc` implementation
and an injected clock. `tests/no_fork_edges.rs` (feature `integration`) checks that no unmarked launch of
another harness program exists in the source. The store's own handling of locks, tokens and snapshot
revisions is tested in the store crates, not here.
