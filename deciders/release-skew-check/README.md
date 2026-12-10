# release-skew-check

Files `incident:release-skew` when live `spira-*` units have run from more than one release for
longer than `SPIRA_RELEASE_SKEW_MAX_SECS`: a process from an old release keeps spawning successors
from itself, so landed fixes are not in force. A dwarf that started before the last activation and
is within `SPIRA_RELEASE_SKEW_DWARF_MAX_SECS` of its start is finishing on the release it was called
from, and does not count. Once one release is live again the held incident clears.

`source-disk` lists the active `spira-*` units and answers, for each that names its
`SPIRA_RELEASE`, the release (its link resolved, last path segment), its start and whether it is a
dwarf; the time `current` beside the release roots was last repointed; the two limits, which it
reads from its environment with the defaults the sentinel pass used (3600 and 14400 seconds); and
the held alarms. A unit manager it cannot list is an error answer, which raises and clears nothing.

It declares no keys. It carries `since`, when more than one release was first seen live, which the
sentinel pass kept in a `release-skew.since` stamp file.
