# reconciler-flow

`reconciler-flow` judges whether work is moving through the pipeline at its usual rate. Structural checks
say whether the parts are in place; these flow invariants say whether beads actually advance: the backlog
drains, each stage keeps its velocity, beads do not dwell, rounds do not flip back to red. The crate is a
library of two halves. `core` is pure and turns observed numbers into a
`reconciler_engine::core::RawStatus`. `io` reads the numbers from the time series under `<run>/tsd/`, the
lifecycle rows. The scheduler's `reconciler-flow` task
(`spira-runtime/src/watchers/reconciler_flow.rs`, fed by `spira-runtime/src/world.rs`) calls both, applies
hysteresis from `reconciler-engine`, and mails the Concierge on a confirmed gap. A flow gap has no remedy.

## Interface

`core` functions, each returning a `RawStatus`:

| Function | Invariant key in the task | Gap when |
|---|---|---|
| `backlog_trend_raw` | `flow:backlog` | the backlog (work not under a manual hold inside its review-by time) exceeds 1.25 times its trailing average |
| `velocity_raw`, `velocity_of_repos` | `flow:velocity:queue` | a repo has unheld work waiting and its lifecycle landings (from `spira-lc dwell`) are below a configured floor or below a fraction of its own baseline |
| `dwell_raw` | `flow:dwell:bead:<state>`, `flow:dwell:batch:<state>` | the p95 of stays that ended in the window exceeds the limit, or twice the baseline when no limit is set |
| `round_health_raw` | `flow:round-health` | transitions back to red after CERTIFIED or LANDED are too frequent |
| `idle_capacity_raw` | `flow:idle-capacity` | two samples a pass apart both show room under the binding limit while ready work exists |
| `sentinel_overrun_raw` | `flow:sentinel-overrun` | a sentinel pass ran longer than twice its period |
| `rework_raw` | `flow:rework` | reopens per landed bead exceed one, or there were reopens and nothing landed |
| `dwell_regression_raw` | `flow:dwell-regression:<state>` | a state's p90 dwell exceeds three times its trailing baseline |

`io` functions used by the scheduler: `stage_rows`, `dwell_metrics`,
`round_health_metrics`, `rework_metrics`, `dwell_regression_metrics`, `backlog_of`, `is_waiting_unheld`,
`backlog_baseline_in_process`, `append_backlog_sample_in_process`, `slots_samples_in_process`,
`sentinel_pass_wall_seconds`; and, for the instant a reading next changes with nothing written, `ages_out_next`,
`stage_ages_next`, `backlog_turns_at` and `slots_settle_at`.

Config keys read by the task: `SPIRA_RUNTIME_RECONCILER_BACKSTOP_SECS` (the least time between looks), `SPIRA_FLOW_WINDOW_HOURS`,
`SPIRA_FLOW_BASELINE_HOURS`, `SPIRA_FLOW_GRACE_SECS`, `SPIRA_FLOW_UNOBSERVABLE_GRACE_SECS`,
`SPIRA_FLOW_REWORK_WINDOW_HOURS`, `SPIRA_FLOW_SENTINEL_PERIOD_SECS`, `SPIRA_RECONCILER_SHADOW_KINDS`,
`SPIRA_FLOW_VELOCITY_FLOOR` and `SPIRA_FLOW_DWELL_LIMIT_SECS` (the floor and limit).

## State it owns

The `backlog` time-series family under `<run>/tsd/`: one sample of the backlog count per pass, appended by
`append_backlog_sample_in_process`. The hysteresis and alerted maps (`reconciler-flow-state.json`,
`reconciler-flow-alerted.json` in `reconciler-engine`'s `paths`) are carried by the task.

## How it works

The task keeps no period. It looks when what it reads is written, when a grace ends, and at the first instant
a reading can differ with nothing written: a row or landing leaving a window, the backlog's trailing mean
crossing its ceiling, a slots sample having stood long enough.

Each pass the scheduler builds a snapshot. `stage_rows` reads the `bead-stage` family, one row per lifecycle
transition. The metric functions reduce those rows to a current window and a trailing baseline:

- Velocity is events per hour into the queue stage over the window and over the baseline.
- Dwell is computed per state from whole stays that ended in the window. Bead states judged are READY,
  WORKING, SUBMITTED, IN_DELIVERY and REWORK; batch states are OPEN, CI_RUNNING, GREEN, ATTRIBUTING and
  REBUILDING. Terminal states are not judged.
- Round health counts flips back to red and all transitions in both windows.
- Rework counts transitions to REWORK and beads landed over its own, longer window.

The backlog count is the number of open beads whose lifecycle row is unfinished; it is compared with the
average of the stored samples and then appended as a new sample. Idle capacity reads the two newest samples
of the `slots` family and the scheduler's own statement of which limit binds.

`core` then applies thresholds that guard against noise: a rate from fewer than a minimum number of events
is not evaluated; a baseline of zero means no history and is satisfied; a percentile from fewer transitions
than the percentile needs is not compared; a zero rate with nothing waiting is quiet, not stalled.

Every reading that cannot be taken becomes `RawStatus::Unobservable`, never satisfied. The task holds
unobservable readings to their own, separate grace period, records every verdict as a `reconciler-status`
row, and sends one mail to the Concierge per gap streak. A key on `SPIRA_RECONCILER_SHADOW_KINDS`, named by
its full `flow:*` key, is recorded but not mailed. The rework invariant is report-only until the stage
history covers the baseline window.

## How it fails

- Time-series endpoint or family unreadable: `stage_rows` returns `Err`; every invariant that depends on it
  reads unobservable and is mailed once it outlasts the unobservable grace.
- No samples yet for backlog or slots: the baseline is zero or the pair is missing; backlog reads satisfied,
  idle capacity reads unobservable.
- A sample that cannot be appended returns `Err` to the caller; the judgement for this pass stands.

## How it is tested

`core` and `io` have unit tests over fixed numbers and hand-built rows. `tests/store_parity.rs` (feature
`integration`) replays the checked-in fixture `tests/fixtures/bead-stage-20261127.ndjson`, about sixteen
thousand stage rows, through the metric functions and compares against expected values.
`tests/no_fork_edges.rs` checks for unmarked launches of harness programs. The task's `judge` function is
tested in `spira-runtime` (`tests/world_flow_export.rs` and the module's own tests). The functions that
query through an external `duckdb` program (`duckdb_json`, `backlog_baseline`, `append_backlog_sample`,
`slots_samples`) have no caller in the scheduler and are not exercised against a real binary.
