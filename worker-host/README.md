# worker-host

The host program: it starts, stops, restarts and reads systemd units, and runs the commands tasks
run, for the scheduler. It runs the shared unit verbs (`unit.start`, `unit.stop`, `unit.restart`,
`unit.facts`, `unit.start_installed`), `sentinel-call`'s dwarf starts and preemptions and its
hold-file write, `persona.ops`'s session work, `broker.exec`'s work requests, `asks.verify`'s
check commands, `overrides`'s apply pass and `watch.store_unit`'s unit read. It reads the host
for the watchers: the cgroup counters `watch.dwarf_usage` and `watch.unit_usage` sample and push
(the unit sampler's previous counters live here), the backup stamps of `watch.backup_age`, the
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
