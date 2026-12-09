# reconciler

`reconciler` holds the deterministic duties of the host: for each gap between what the host should look
like and what it does look like, a row of the reconciler's one engine (`rows`, below) takes one bounded
step, or, when it declares none, hands the gap to Ops after grace. The library is run in-process by the
scheduler's `reconciler` task (`spira-runtime/src/watchers/reconciler_rows.rs`); there is no program.
Two standing duties sit beside the rows: the hold sweep and the suspension reminders, each its own scheduler task
(`hold-sweep`, `suspension-reminders`). Hysteresis and the engine come from `reconciler-engine`; desired values come
from `desired-state`.

## Interface

Library entry points used by the scheduler: `Config`, `Seams`, `Host` (a trait for in-process reads),
`checks_of`, `observe_holds`, `observe_reminders`, `hold_record`, `sweep_holds`, `plan_reminders`,
`perform_remedy`, `rows`.

Config keys read by `Config::from_lookup`: `SPIRA_RUN`, `SPIRA_RECONCILER_GRACE_SECS`,
`SPIRA_RECONCILER_SHADOW_KINDS`, `SPIRA_DISK_FLOOR_PCT`,
`SPIRA_UNTAGGED_IMAGES_MAX`, `SPIRA_MAX_DWARVES`, `SPIRA_MAX_LIVE_DWARVES`, `SPIRA_QUEUE_DIR`,
`SPIRA_REPO_MAP`, `SPIRA_RELEASES`, `SPIRA_DOLT_DATA`, `SPIRA_MAIL`, `SPIRA_CTRL`, `SPIRA_INSTANCE`,
`COCKPIT_DASHBOARDS`, `SPIRA_DISK_PATHS`, `SPIRA_STRANDED_RUNNER_MIN_AGE`, `SPIRA_MAIN_HEALTH_ACTIVATION_GRACE_SECS`,
`SPIRA_MAIN_HEALTH_FENCE_DEADLINE_SECS`, `SPIRA_PREFLIGHT_WALL_SECS`,
`SPIRA_NO_PROGRESS_BREAKER_CLAIMS`, `SPIRA_NO_PROGRESS_BREAKER_WINDOW_MINUTES`, `SPIRA_METRICS_ENDPOINT`.

The scheduler's cadence key is `SPIRA_RUNTIME_RECONCILER_BACKSTOP_SECS`, the longest a pass may be put off.

## State it owns

| File | Format |
|---|---|
| `<run>/reconciler.log` | One line per decision. |
| `<run>/main-health-tree`, `main-health-<class>.log`, `main-health-deny-list`, `main-health-verdicts.json` | A scratch checkout of the landing ref, the fence output, the registry snapshot lint reads (`test-registry deny-list`) and cached verdicts. A cached lint verdict stands only while the registry rows are unchanged. |

The hold sweep and the reminders carry their own state in their tasks' journaled books (`hold-sweep.json` for a shell reader of the sweep's last run).

## How it works

### Rows

The duties below are rows of `reconciler_engine::table::Engine`. A row is
built by `rows::duties` (`duty_row`, `hold_lift_row`) over the same observers the checks used, or by `rows::fleet_row`, and
`rows::world::duties` wires every row but the fleet's over a `World`. A step is bounded to one object and is judged by the gap it leaves.

| Row | Gap (unit) | One step |
|---|---|---|
| `units` | declared units not running | `systemctl --user start` or `enable` of one unit; a unit a live release activation waits on is deliberate, and a query that cannot be answered reads unknown |
| `fleet` | builders short of the claimable work, bounded by `SPIRA_MAX_LIVE_DWARVES` | one call of the scheduler for builders |
| `lc-orphans` | items in delivery with no open batch | `spira-lc requeue-orphans --apply --only <item>` |
| `batch-landed` | green batches whose head is on the land ref | `spira-lc land` of one batch |
| `queue-mergeable` | certified branches that no longer merge | `queue eject` of one branch |
| `queue-stranded-runs` | CI jobs stranded with no runner; the forge is asked only for a repository whose queued-job deadline is due | `forge` rerun of one job |
| `junk-row` | ready rows that name no item | `spira-lc drop` of one row |
| `disk` | percentage points under `SPIRA_DISK_FLOOR_PCT`, summed over paths | one prune step for each path under its floor |
| `hold-lift` | waits whose recorded time has passed and that the no-progress breaker has not tripped | `spira-lc unhold` of one wait |
| `cockpit`, `release`, `untagged-images`, `queue-lock-age`, `main-health`, `epic-edges` | a missing session or dashboard; a production checkout off the activated release; dangling images over the bound; a stale queue lock; a landing ref failing the fence; a `blocks` edge on an open epic | the owner's verb where one exists (`cockpit` rebuild, `bead dep convert`); a row with none declared hands the gap to Ops once it has stood `SPIRA_RECONCILER_GRACE_SECS` |

One more row, `transition-topics` (`rows::transitions`), backs up the store's publisher. Its gap is the number of
recorded transitions whose retained `bead/<id>/state` value is not their message, judged over every live record and
every ended one this process saw live and has not heard end, or whose topic says live or `DROPPED`. One step is `spira-lc republish-state` of one bead. A commit
younger than two seconds is still on its way, and the retained values are unknown, not stale, while the broker is not
mirrored.

The units row persists nothing: it runs on a unit's change and on every backstop pass, so a unit that went down while the runtime
was stopped is started by the first backstop pass after the start. 
`perform_remedy` carries the acts out. Remedy steps that are `spira-lc` verbs the store serves go over the store's
socket; the rest run as bounded child programs.

The hold sweep (`reconciler_engine::holds`, through `hold_sweep::Live`, which reads holds and mailboxes and writes
through `spira-lc`) runs when a record it wakes on or a hold-diagnosis file changes, and at the earliest time it has
armed: an ask's re-raise or resurface, a manual hold's reminder, or a diagnosis deadline. With none of those it arms
nothing. A pass that cannot read the holds or the asks keeps the time the last one armed. Suspensions in the control file whose `until` date
has passed, or whose owner has landed, get one reminder each.

## How it fails

- A config key that does not resolve: `Config::from_process` returns the error and the task refuses.
- An input an observer cannot read yields an unknown reading for that row, which hands off after grace like a gap.
- A remedy step that fails or times out is logged; the next pass sees the gap persist and the engine backs the row off.
- `requeue-orphans` whose dry run cannot be read applies nothing and says so.

## How it is tested

Unit tests in `src/lib.rs` cover each observer against a fake `Host` or stand-in programs created with
`testkit`, `perform_remedy`, and reminders. `hold_sweep.rs` carries its own unit tests with
recorded store answers. `tests/no_fork_edges.rs` (feature `integration`) checks the source for unmarked
launches of harness programs; remedy programs are the marked exception. The scheduler-hosted rows are tested
in `spira-runtime/tests/it/reconciler_rows.rs` and `watcher_reconciler.rs`, and the simulator's tests under `sim/tests/`
drive the rows, including the six moved checks. Remedies against a real unit manager, forge or container store are not exercised.
