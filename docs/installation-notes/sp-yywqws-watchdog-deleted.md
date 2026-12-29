# sp-yywqws: the watchdog is deleted; nothing holds an incident alarm or probes the page path

The bead store (`dolt-beads.service`) and the metrics store (`spira-metrics-vm.service`) restart without
limit, like the scheduler. The scheduler recovers from a crash loop under systemd alone; the
`spira-scheduler-not-turning` rule pages when it stops turning.

An install stops and removes `spira-watchdog-<instance>.service` and `.timer` and the run files
`watchdog-incident.json`, `watchdog-restarts.json` and `alarms-pages.tsv`. The `spira-watchdog` program and
its `alarm/watchdog` topic are gone.

The `incident.alarms` and `incident.probe` tasks, and the `incident alarm <title>`, `incident alarms-pass`
and `incident page` verbs, are gone. `incident alarm --clear` and `incident clear-retired` stay. The batcher no
longer publishes `alarm/round-pause:<repo>` or `alarm/round-unjudged:<repo>`; the pause and the refusal to cut
stand as before. A finding the intake once held as an alarm (the home repository's incident lane, including a
local red and an unverified land, or a repeat-refused run) is filed as a bead like any other repository's. Activation clears the held alarms listed in `spira/retired-alarms`.

Configuration keys no longer read: `spira.watchdog_every_secs`, `spira.watchdog_unit`,
`spira.watchdog_unit_log` and `spira.runtime_incident_alarms_secs`. `SPIRA_WATCHDOG_BOUND_SECS` stays: the
alert rule reads it.

Not in this change: the incident library's remaining clear code (`alarm --clear`, `clear-retired`, the
`incident-alarms.tsv` state file and the held-alarm recovery rule) stays until a release carrying this one is
in effect and has cleared what was held; `incident-alarms.tsv` is removed then.
