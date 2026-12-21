# drift-check

Files `incident:unit-drift` while installed units or drop-ins are ones this install does not ship.
It escalates while nobody acts on it and stands until its probe reads clean. A probe that gives no
verdict `UNREADABLE_LIMIT` (3) passes in a row files `incident:drift-unreadable-units`, cleared at
its next verdict.

A unit list other than the one last raised clears the held unit-drift alarm first and then raises,
so the intake takes the new title; the same list waits for the intake's reminder interval. With
the `unit-drift` cause suspended nothing is cleared and the alarm is asked for only when due.

`source-disk` reads the unit directory against the manifest, whether `unit-drift` is
suspended, and the held alarms. Each read with a unit verdict also pushes
`spira_unit_drift_unshipped`, the number of `UNSHIPPED` unit files, which the Grafana rule
`spira-unit-drift` reads. The decider declares no keys.

It carries what the sentinel kept in its conditions directory: the count of passes without
a verdict, the unit list last raised, and a changed list between its clear and its raise.
