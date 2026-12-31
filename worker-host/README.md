# worker-host

The host program: it starts, stops, restarts and reads systemd units, and runs the commands tasks
run, for the scheduler. It runs the shared unit verbs (`unit.start`, `unit.stop`, `unit.restart`,
`unit.facts`, `unit.start_installed`), `sentinel-call`'s dwarf starts and preemptions and its
hold-file write, `broker.exec`'s work requests, `asks.verify`'s
check commands, `overrides`'s apply pass, `watch.store_unit`'s unit read and
`watch.alarm_delivery`'s read of Grafana's send counters and test post. It reads the host
for the watchers: the cgroup counters `watch.dwarf_usage` and `watch.unit_usage` sample and push
(the unit sampler's running totals are in `$SPIRA_RUN/unit-usage.json`), the backup stamps of `watch.backup_age`, the
alarm-attempt record of `incident.probe`, the design pages and mail of `design-asks`, the store's
grant verdict and the release's waiting record of `writer-grants`, and the filing outboxes
`intake.filings` reads and acknowledges over ssh.

`program.json` names the effects it runs. A task requests one by its own name; the scheduler sends
it here as one message and turns the reply into the effect's outcome. A program that is not
running, or answers past the effect's deadline, fails the request naming the program. A message
sent while every started instance is busy starts another, so a long work request never holds a
builder's start up.

A unit it starts is a transient unit of the user manager, not a child of this program: the
scheduler restarts the program at every activation and the unit runs on.

## Attempts on a registered executor

`sentinel-call.observe` reconciles each open attempt (`attempts::reconcile`). An attempt that records a
registered executor (`spira-lc show-attempt` reports it as `executor`) is settled only when that executor's
adapter answers `status` with `ended` for the attempt: the controller unit missing, a `stop` that exits 0, a
restart or an executor the config no longer resolves leave it open with its slot held. The pass reads the
executor from the store and resolves its adapter from the config it reads then, so it needs nothing the dwarf
left behind. A live controller unit is not asked: a `RESERVED` or `STARTED` attempt moves to `RUNNING`, a
`RUNNING` one waits for the unit's exit, and once the unit is gone `ended` settles from that exit
(`COMPLETED` on 0, else `FAILED` naming the code or signal; `CANCELLING` becomes `CANCELLED`). The manager
collects a unit when it ends and then reports no exit for it, so the unit's first `ExecStopPost`
(`worker-host record-exit`, ahead of the session reap) keeps it in `$SPIRA_RUN/attempt-exits/<attempt-id>`.
A record never settles anything by itself; it is removed when its attempt settles, or by the next pass
if the attempt was settled elsewhere. A local attempt settles by the same record on the pass that finds its
unit gone. With no exit witnessed the attempt is `FAILED` and its outcome says so. An unconfirmed attempt is listed as
unanswered with its reason, recorded as `awaiting_since` and `awaiting_why`, and asked again on the next pass;
a `CANCELLING` one is also asked to `stop`. No timer frees it. The way past an adapter that never answers is
`spira-lc release-attempt <attempt-id> --by <who> --why <text>`, which records who released it and why.
