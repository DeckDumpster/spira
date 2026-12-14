# failed-unit

Raises one alarm for each unit that has stood failed for `SPIRA_FAILED_UNITS_WARN_MINS`, clears it
when the unit is no longer listed, and reminds once in 24 hours while it stands. It carries the
time it first saw each failed run, because a unit that crash-loops restarts its own clock every
time. It also clears a held alarm that names no watcher once the sweep finds it ended. It reads the `sweep.failed-units` reading of the `source-tower` program each time it wakes,
which is at least every 30 minutes and when a unit's warning age is reached.
