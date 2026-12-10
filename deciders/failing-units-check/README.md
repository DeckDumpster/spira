# failing-units-check

Raises `incident:failed-unit-<unit>` for a unit that has failed `SPIRA_FAILED_UNIT_RUNS`
consecutive runs. A run counts once, by its invocation: a unit still failed in the same invocation
keeps its count, a new failed invocation adds one, a unit between runs (activating, deactivating,
reloading) keeps its count, and any other state, or a stop by SIGTERM, drops it. The condition
clears, and the beads it filed close, once the unit stops failing.

`source-disk` answers the units the manager reports failed (control-plane-suspended ones left out)
and, for each of them and each unit the decider asked about, its run: active state, invocation,
result, and whether it was stopped by SIGTERM; no run when the unit cannot be read. A unit manager
it cannot ask raises and clears nothing.

It carries the tally the old `failed-runs.tally` file kept: each counted unit's last failed
invocation and its count. The units in it are asked about on each wake; one whose run cannot be
read keeps its count.
