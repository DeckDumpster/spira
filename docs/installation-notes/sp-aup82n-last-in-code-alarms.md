# sp-aup82n: the last three in-code alarms are gone

The queue throttle raises nothing when it engages or lifts. Its behaviour, its stamp file and the
`throttle/queue` topic are unchanged.

Unit drift and a held round slot are Grafana rules:

- `spira-unit-drift` now reads `spira_unit_drift_files{kind}` (`unshipped`, `retire-now`, `missing`,
  `differs`), which replaces `spira_unit_drift_unshipped`, and pages for all four. Runbook
  `sop-unit-drift-deliberate-local-units`.
- `spira-round-slot-held` pages when one holder keeps the host round slot through three
  `SPIRA_ROUND_CERTIFY_WALL_SECS` while a pass waits. Runbook `sop-alarm-round-slot-held`.

The "drift check cannot run" alarm (`incident:drift-unreadable-units`) is deleted. A probe with no
verdict pushes nothing, and `spira-unit-drift-no-series` pages when the series stays missing. Same
runbook as `spira-unit-drift`.

Activation clears the held `incident:queue-throttle-engaged`, `incident:queue-throttle-lifted`,
`incident:unit-drift`, `incident:drift-unreadable-units` and the retained `alarm/host-round-slot`. An
installation writes the two runbooks on its own shelf and reloads the alert rules.

The `worker-host` verbs `sentinel-pass.alarm` and `sentinel-pass.condition`, which no task asked for,
are gone. The configuration key `spira.conditions_max_file` is no longer read.
