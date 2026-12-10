# release-currency-check

Raises `incident:release-stale-<unit>` for each unit that has run off the current release for
`SPIRA_RELEASE_STALE_SECS`: landed fixes are not in force in it. A unit renders a release by name,
or renders `current` and runs a process started from an older release whose executable is no longer
what the current one ships. The condition clears, and the beads it filed close, once the unit is on
the current release.

`source-disk` reads the current release (the `current` link under `SPIRA_RELEASES`) and the units
matching `SPIRA_RELEASE_CURRENCY_UNITS` that are off it, each with the release it started from; it
reads each process's executable to tell. No release store, no `current` link, or a unit manager it
cannot ask raises and clears nothing.

It carries only its standing conditions.
