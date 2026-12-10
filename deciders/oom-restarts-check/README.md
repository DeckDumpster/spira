# oom-restarts-check

Raises `incident:oom-killed-<unit>` for a unit the OOM killer stopped within the hold window
(`SPIRA_OOM_HOLD_SECS`, six hours by default): `Restart=` brings such a unit straight back, so it
never shows as failed. A unit is seen killed when the manager reports its latest stop as
`oom-kill`; the condition stands from that pass until the hold has passed since the last kill, then
clears and the beads it filed close.

`source-disk` answers each unit matching `SPIRA_OOM_UNITS` (`spira-*` by default) that counts
restarts, with its restart count and latest result, and the hold; both keys are read from the
program's environment, as the sentinel pass did. A unit manager it cannot list raises and clears
nothing.

It carries what the old `oom-restarts.state` file kept: each listed unit's restart count and when
it was last seen OOM-killed.
