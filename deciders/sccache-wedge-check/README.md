# sccache-wedge-check

A wedged sccache server leaves every build blocked on its socket at zero CPU while nothing times
out. A live build unit with processes whose cgroup CPU counter has not moved for
`SPIRA_SCCACHE_WEDGE_MINS` is the stall: the check asks for a restart of the server's unit, and
when the restart has answered files `incident:sccache-wedge` naming the flat units and whether the
restart took. A reading with no flat unit clears the held incident. Every reading notes the
server's health in the gate-death ledger (`sentinel-pass.sccache_note`).

`source-disk` lists the live (active, activating, deactivating) `spira-*` build units — round and
gate scopes, dwarves, gate workers and batchers — that have a cgroup, and answers each one's
`cpu.stat` usage and `pids.current` under `SPIRA_CGROUP_ROOT`; the bound in seconds, which it reads
from its environment with the sentinel pass's default of ten minutes; the server's unit name; and
the held alarms. A unit manager it cannot list is an error answer, which does nothing.

It declares no keys. It carries each unit's last CPU counter with the second that value was first
seen, which the sentinel pass held in its process, and the flat units a restart is outstanding for.
