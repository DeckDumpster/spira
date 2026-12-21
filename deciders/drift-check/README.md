# drift-check

Asks `source-disk` to read the unit directory against what the active release ships. The read pushes
`spira_unit_drift_files{kind}`: the number of files that are `unshipped`, `retire-now`, `missing` or
`differs`, which the Grafana rule `spira-unit-drift` reads. A read with no verdict (the probe
could not tell, or ran from a release that is not in force) pushes nothing.

The decider raises no alarm and declares no keys.
