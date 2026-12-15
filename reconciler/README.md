# reconciler

`reconciler` holds the deterministic duties of the host: for each gap between what the host should look
like and what it does look like, a decider on the scheduler (`deciders/<name>/`) takes one bounded
step, or files the gap as an incident after grace. The library supplies what those deciders and the programs
under them read and run; there is no program and no `reconciler` task.
One standing duty sits beside them: the hold sweep, its own scheduler task (`hold-sweep`). Hysteresis comes from
`reconciler-engine`; desired values come from `desired-state`.

## Interface

Library entry points used by the scheduler: `Config`, `Seams`, `Host` (a trait for in-process reads),
`checks_of`, `perform_remedy`.

Config keys read by `Config::from_lookup`: `SPIRA_RUN`, `SPIRA_RECONCILER_GRACE_SECS`,
`SPIRA_RECONCILER_SHADOW_KINDS`, `SPIRA_MAX_DWARVES`, `SPIRA_MAX_LIVE_DWARVES`, `SPIRA_QUEUE_DIR`,
`SPIRA_REPO_MAP`, `SPIRA_RELEASES`, `SPIRA_MAIL`, `SPIRA_INSTANCE`,
`SPIRA_MAIN_HEALTH_ACTIVATION_GRACE_SECS`,
`SPIRA_MAIN_HEALTH_FENCE_DEADLINE_SECS`, `SPIRA_NO_PROGRESS_BREAKER_CLAIMS`, `SPIRA_NO_PROGRESS_BREAKER_WINDOW_MINUTES`, `SPIRA_METRICS_ENDPOINT`.

The scheduler's cadence key is `SPIRA_RUNTIME_RECONCILER_BACKSTOP_SECS`, the longest a pass may be put off.

## State it owns

| File | Format |
|---|---|
| `<run>/reconciler.log` | One line per decision. |
| `<run>/main-health-tree`, `main-health-<class>.log`, `main-health-deny-list`, `main-health-verdicts.json` | A scratch checkout of the landing ref, the fence output, the registry snapshot lint reads (`test-registry deny-list`) and cached verdicts. A cached lint verdict stands only while the registry rows are unchanged. |

The hold sweep carries its own state in its task's journaled book (`hold-sweep.json` for a shell reader of the sweep's last run).

## How it works

### Deciders

Every duty is a decider on the scheduler (`deciders/<name>/`): `fleet` and `lc-orphans` among them, each handed the unit facts it needs by the host program (`unit.live_dwarves`, `unit.live_rounds`) rather than reading the unit manager.

`junk-row`, `hold-lift` and `epic-edges` take one step per turn from the store and hand a gap they cannot close to an incident. `units`, `disk`, `cockpit`, `release`, `untagged-images` and `queue-lock-age` are deciders over what the `source-host` program reads, which also runs their steps. `batch-landed`, `queue-mergeable`, `queue-stranded-runs`, `main-health` and
`transition-topics` are deciders over what the `source-reconciler` program reads of git, the forge and the broker;
`observe_main_health` is the fence read it runs.

`perform_remedy` carries the acts out. Remedy steps that are `spira-lc` verbs the store serves go over the store's
socket; the rest run as bounded child programs.

The hold sweep decides in `deciders/hold-sweep`; this crate carries only what it files (`hold_sweep::Filing`).

## How it fails

- While `local/main` is ahead of the active release, lint is not judged: it reads pending until `SPIRA_MAIN_HEALTH_ACTIVATION_GRACE_SECS` after the ref first moved onto a commit the release lacks (its reflog), then a gap. With no reflog entry to date that move, the row is unknown.
- With `spira.home_repo_ships_release` `false` the row never reads "pending activation" or the activation gap: lint is judged on `local/main` and the ahead-of-release time is 0, so `spira-activation-lagging` and `spira-main-health-unanswered` do not page for it.
- A config key that does not resolve: `Config::from_process` returns the error and the task refuses.
- An input an observer cannot read yields an unknown reading for that row, which hands off after grace like a gap.
- A remedy step that fails or times out is logged; the next pass sees the gap persist and the engine backs the row off.
- `requeue-orphans` whose dry run cannot be read applies nothing and says so.

## How it is tested

`tests/it/` (feature `integration`) judges the activation lag against a real repository. Remedies against a real unit manager, forge or container store are not exercised.
