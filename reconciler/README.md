# reconciler

`reconciler` is the structural control loop: it compares what the host should look like with what it does
look like, across fourteen invariants, and for each gap either runs one deterministic remedy or mails the
Concierge. It also sweeps held beads and reminds owners of expired suspensions. The pass logic lives in the
library so the scheduler's `reconciler` task (`spira-runtime/src/watchers/reconciler.rs`) runs it in-process;
the `reconciler` program runs the same pass from a shell and adds two verbs for the goodput loop. Hysteresis,
alert rules and the goodput pass itself come from `reconciler-engine`; desired values come from
`desired-state`.

## Interface

Program `reconciler`:

| Verb | Purpose |
|---|---|
| `--pass` | One structural pass (`reconciler::run_pass`). |
| `goodput-pass` | One pass of the goodput loop, as its own process. |
| `arm-check <kind> [--disarm]` | Prints each arming precondition's verdict, the kind's would-be steps from retained shadow passes, and the `spira-config set` command that arms (or disarms) the kind. Writes nothing. |

Any other argument prints usage and exits 2. A failed verb prints `reconciler: <error>` and exits 1.

Library entry points used by the scheduler: `Config`, `Seams`, `Host` (a trait for in-process reads),
`observe`, `observe_groups`, `checks_of`, `decide`, `perform`, `prune`, `sweep_holds`, `judge_holds`,
`plan_reminders`, `Rules`, `Act`, `Book`, `INVARIANTS`.

Config keys read by `Config::from_lookup`: `SPIRA_RUN`, `SPIRA_RECONCILER_GRACE_SECS`,
`SPIRA_RECONCILER_EFFECT_PASSES`, `SPIRA_RECONCILER_SHADOW_KINDS`, `SPIRA_DISK_FLOOR_PCT`,
`SPIRA_UNTAGGED_IMAGES_MAX`, `SPIRA_MAX_DWARVES`, `SPIRA_MAX_LIVE_DWARVES`, `SPIRA_QUEUE_DIR`,
`SPIRA_REPO_MAP`, `SPIRA_RELEASES`, `SPIRA_DOLT_DATA`, `SPIRA_MAIL`, `SPIRA_CTRL`, `SPIRA_INSTANCE`,
`COCKPIT_DASHBOARDS`, `SPIRA_DISK_PATHS`, `SPIRA_STRANDED_RUNNER_MIN_AGE`, `SPIRA_MAIN_HEALTH_ACTIVATION_GRACE_SECS`,
`SPIRA_MAIN_HEALTH_FENCE_DEADLINE_SECS`, `SPIRA_PREFLIGHT_WALL_SECS`,
`SPIRA_NO_PROGRESS_BREAKER_CLAIMS`, `SPIRA_NO_PROGRESS_BREAKER_WINDOW_MINUTES`, `SPIRA_METRICS_ENDPOINT`.
`goodput-pass` also reads `SPIRA_RECONCILER_PASS_TIMEOUT_SECS`.

The scheduler's cadence keys are `SPIRA_RUNTIME_RECONCILER_SECS` for the minimum gap between structural passes and `SPIRA_RUNTIME_RECONCILER_BACKSTOP_SECS` for the longest a pass may be put off, and
`SPIRA_RUNTIME_RECONCILE_GOODPUT_SECS` for the goodput pass.

`causal-map.toml` in this crate is the reviewed seed file of weights the goodput loop ranks with: one
`[[weight]]` per section kind (`Alarms`, `Lifecycle`, `DwarfFleet`, `VmPool`, `Gate`, `Supply`, `Host`).

## State it owns

| File | Format |
|---|---|
| `<run>/reconciler.lock` | An empty file held with a non-blocking exclusive `flock` for the length of a `--pass`. |
| `<run>/reconciler.log` | One line per decision. |
| `<run>/reconciler-state.json`, `reconciler-effects.json`, `reconciler-alerted.json` | Hysteresis, pending remedy effects and alerted streaks (formats in `reconciler-engine`). |
| `<run>/reconciler-holds.json` | The hold sweep's last run and last action per hold. |
| `<run>/reconciler-reminders.json` | Suspension reminders already sent. |
| `<run>/reconciler-pass.stamp` | Epoch seconds of the last pass, written even when the pass was skipped. |
| `<run>/main-health-tree`, `main-health-<class>.log`, `main-health-verdicts.json` | A scratch checkout of the landing ref, the fence output and cached verdicts. |

When the scheduler hosts the pass, the three JSON maps are carried in the task's journaled state instead.

## How it works

A pass first asks whether it may act. If `<run>/world.halted` exists, or the `remedies` lane is stopped on
every registered repository, it logs why, stamps the pass and returns.

Otherwise `observe_groups` runs every invariant's observer once, each on its own thread, and records its
wall time as a `reconciler-invariant` point. An observer returns `Check` values: a key, a `RawStatus`, and
the `Remedy` to use if it is a gap. An observer that panics yields one unobservable check for its invariant.

| Invariant | Gap | Remedy |
|---|---|---|
| `units` | A declared unit is not enabled or not active (`units:*`, `units-timer:*`, `units-daemon:*`, `store:*`). A unit suspended in the control file reads as deliberate. A daemon that reads `activating` while the live release activation waits on it (asked of `release activating`) reads as deliberate, `waiting on activation <sha>`, with no remedy: a restart would reset its start timeout and the activation could never see it fail. If the release component cannot answer, that unit reads unobservable and is not restarted. | `systemctl --user enable --now` or `restart`; otherwise escalate. |
| `fleet` | A builder partition has claimable beads and fewer live dwarves than desired (`fleet:<labels>`). | Ask the sentinel's call pass to run (`CallWanted`). |
| `cockpit` | The operator's tmux server lacks a session or a dashboard, unless the layout was taken down on purpose. | Rebuild the cockpit, or `layout ensure` when only a dashboard is missing. |
| `release` | The production checkout is neither the activated release nor on the main branch. | Escalate; the checkout is never written. |
| `disk` | A watched path is below `SPIRA_DISK_FLOOR_PCT` free (`disk:<path>`). | Reap build output of landed worktrees and prune dangling container images and volumes; for the store's data directory, start its online collection unit. |
| `untagged-images` | More dangling container images than `SPIRA_UNTAGGED_IMAGES_MAX`. | Escalate. |
| `queue-mergeable` | A queued branch no longer merges onto its base. | Hand the branch back through the `queue` tool. |
| `queue-lock-age` | A queue lock file is older than its bound. | Escalate. |
| `queue-stranded-runs` | A CI job sat queued past `SPIRA_STRANDED_RUNNER_MIN_AGE` with no runner. | Re-run the workflow through `forge`, waiting for the cancel. |
| `lc-orphans` | The lifecycle store reports beads in delivery with no batch. | `spira-lc requeue-orphans --apply`, re-probed first. |
| `batch-landed` | A green batch's head is already on the landing ref but the batch is still open. | A `spira-lc` write that records the landing. |
| `junk-row` | A READY lifecycle row names no bead in the content store. | A `spira-lc` write that removes the row. |
| `epic-edges` | A `blocks` edge points at an open epic, which can never clear. | `bead dep convert` to a parent-child edge. |
| `main-health` | The landing ref fails the `lint` or `lifecycle-guard` fence every branch is judged by. | Escalate at once. |

`decide` runs each check through `reconciler_engine::core::step` with `SPIRA_RECONCILER_GRACE_SECS`. For a
gap past grace:

1. If a remedy was already tried on this streak, it failed: escalate.
2. If the remedy is `Escalate`, escalate.
3. If the invariant's kind (the key up to the first `:`) is on `SPIRA_RECONCILER_SHADOW_KINDS`, log the
   remedy as held, record a `shadow` event and escalate.
4. Otherwise run the remedy, record it on the streak, and add a pending effect to judge on later passes.

An escalation is one mail of kind `alert` to the Concierge per gap streak, carrying desired, observed, how
long, and the last remedy tried. A remedy with no measured effect after `SPIRA_RECONCILER_EFFECT_PASSES`
passes sends a `note`. If a mail cannot be sent the streak is forgotten so the next pass sends it again.

`perform` carries the acts out. Remedy steps that are `spira-lc` verbs the store serves go over the store's
socket; the rest run as bounded child programs. A `CallWanted` act needs the scheduler: under `--pass` it is
logged as not sent.

Keys of things that come and go (stranded runs, landed batches, junk rows, epic edges) are pruned from the
state when their invariant no longer reports them.

After the checks, the hold sweep runs at most every 600 seconds (`reconciler_engine::holds`, through
`hold_sweep::Live`, which reads holds and mailboxes and writes through `spira-lc`). Its actions are logged
and measured under the kind `holds`. Suspensions in the control file whose `until` date has passed, or whose
owner has landed, get one reminder each.

`goodput-pass` builds a `PassConfig` (holder identity, `SPIRA_RECONCILER_PASS_TIMEOUT_SECS` as both lock TTL
and deadline, the shadow list, whether the world is halted) and calls `reconciler_engine::goodput_pass::run`
over the store's socket. Under a halt the pass still runs and records, but takes no step.

## How it fails

- Another `--pass` holds the lock: logs `reconciler: already running — skip` and exits 0.
- World halted or remedies lane stopped: logs `reconciler: skipped — world is halted` or
  `reconciler: refused — <why>`; the stamp is still written.
- A config key that does not resolve: `Config::from_process` returns the error and the verb exits 1.
- An input an observer cannot read yields `Unobservable` for that key, which escalates after grace like a
  gap. The first unobservable read of a unit on a fresh state is not treated as a gap.
- A remedy step that fails or times out is logged; the next pass sees the gap persist and escalates.
- `requeue-orphans` whose dry run cannot be read applies nothing and says so.
- `arm-check` exits 1 with `<kind> is not ready to arm: <failed checks>` when a precondition fails, and with
  a usage line for a kind the arm map does not know.
- `goodput-pass` prints `standby, the lock is held by <holder>` when another pass holds the store lock, and
  fails when the lock, snapshot, record or release could not be read or committed.

## How it is tested

Unit tests in `src/lib.rs` cover each observer against a fake `Host` or stand-in programs created with
`testkit`, the `decide` ladder (grace, remedy, shadow, failed remedy, escalation dedup), `perform`, pruning
and reminders. `hold_sweep.rs`, `arm_check.rs` and `goodput_pass.rs` carry their own unit tests with
recorded store answers. `tests/no_fork_edges.rs` (feature `integration`) checks the source for unmarked
launches of harness programs; remedy programs are the marked exception. The scheduler-hosted pass is tested
in `spira-runtime/tests/it/watcher_reconciler.rs`, and the simulator's idle-host tests under `sim/tests/`
drive the observers. Remedies against a real unit manager, forge or container store are not exercised.
