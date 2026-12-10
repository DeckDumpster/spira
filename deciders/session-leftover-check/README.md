# session-leftover-check

Files `incident:session-leftover-<kind>-<name>` for each podman container, volume or user unit that
names, by its worktree or gate tree, a bead whose session has ended and which has no live holder,
gate run or round. The object is attributed to the first bead it names that has a session; any of
its beads held or owned by a live run keeps it from being a leftover. Detect only: nothing is
removed or stopped. A held alarm is asked again when due; at most `CAP` (20) new ones are raised a
pass, the rest wait for the next. A held alarm whose object no longer stands clears.

`source-disk` lists the containers, volumes and user units (podman, `systemctl --user` and the unit
directory), drops the ones the harness makes for itself and live dwarf units, and answers each
remaining object with the beads it names; for each named bead its latest session, whether it has
a live holder and whether a live gate run or round owns it; and the held alarms. A listing or a
holder read that fails is a failed answer, and nothing is said about any object.

It declares no keys and carries nothing.
