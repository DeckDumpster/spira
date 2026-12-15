# drift-check

Files one incident per class of drift: `incident:checkout-drift` while the production checkout
carries untracked or modified files, `incident:unit-drift` while installed units or drop-ins are
ones this install does not ship, and `incident:bdi-drift` while a declared bulk disk lacks its
per-device dirty cap. These escalate while nobody acts on them. Each stands until its probe reads
clean. A class whose probe gives no verdict `UNREADABLE_LIMIT` (3) passes in a row files
`incident:drift-unreadable-<class>`, cleared at its next verdict. A checkout target that is a
release directory, not a git checkout, is not probed, and the checkout's alarms it holds clear.

A unit list other than the one last raised clears the held unit-drift alarm first and then raises,
so the intake takes the new title; the same list waits for the intake's reminder interval. With
the `unit-drift` cause suspended nothing is cleared and the alarm is asked for only when due.

`source-disk` reads the checkout target (`SPIRA_REPO`, else `SPIRA_RELEASE`, from its environment
as the sentinel pass did), whether it is a release directory, the three probes' verdicts (git
status, the unit directory against the manifest, the `SPIRA_BDI_*` disks), whether `unit-drift` is
suspended, and the held alarms. Each read with a unit verdict also pushes
`spira_unit_drift_unshipped`, the number of `UNSHIPPED` unit files, which the Grafana rule
`spira-unit-drift` reads. The decider declares no keys.

It carries what the sentinel kept in its conditions directory: each class's count of passes without
a verdict, the unit list last raised, and a changed list between its clear and its raise.
