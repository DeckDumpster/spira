# sp-s98hui: per-item stall and five more signals are Grafana rules

New rules, each with a route and a runbook: `spira-lifecycle-edge-stalled`,
`spira-lifecycle-edge-stalled-no-series`, `spira-unit-failed`, `spira-unit-oom-killed`,
`spira-unit-off-release`, `spira-pr-unopened` and `spira-control-store-snapshot-unshipped`. The
runbooks are `sop-alarm-lifecycle-edge-stalled`, `-lifecycle-wait-series-missing`, `-unit-failed`,
`-unit-oom-killed`, `-unit-off-release`, `-pr-unopened` and `-control-store-snapshot-unshipped`; an
installation writes them on its own shelf.

`spira-lifecycle-edge-stalled` (both rules) and `spira-landing-stalled` carry `spira_page: "false"`.
Routes match `spira_rule`, so the label alone does not keep them off the bus.

`spira-landing-stalled` no longer treats an owner heartbeat as progress, and starts its clock again
when a stopped land lane resumes. `spira-control-store-unshipped` also covers a refused upload.

The deciders `failing-units-check`, `oom-restarts-check`, `release-currency-check`,
`pr-stall-check` and `watch-off-box` are gone, with the `repo.branches` sentinel message.
`failed-unit` now only clears alarms, including those the removed checks left standing.

`lc-serve`, the sentinel and `source-disk` push the series the rules read, and the control store
gains the keys `waits/moved/<repo>`. The alert bounds file renders `SPIRA_TRANSITIONS_CUT_BOUND`,
`SPIRA_TRANSITIONS_PR_BOUND` and `SPIRA_TRANSITIONS_ASK_BOUND`; restart the services and reload the
rules together.
