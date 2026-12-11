# strand-check

Strand answers why work is not moving. `source-strand` classifies every partition into rows — a kind,
the bead or `-` it is about, a disposition (`act`, `escalate`, `info`), a detail and an action — and
this decider decides each row's step:

| Step | When |
|---|---|
| nothing | The row is informational. |
| fix | The row has a mechanical fix that has not run in this episode (`stale-blocked`: `content recompute-blocked`). |
| nothing, or hold | Already escalated. An `unrostered` episode holds: its alarm is said again. |
| escalate | The fix ran and the row persists, with `(the mechanical fix ran and did not clear it)`. |
| nothing | Younger than `SPIRA_STRAND_GRACE`. An `unrostered` row is not given the grace. |
| escalate | Otherwise. |

An episode is one row standing continuously; it is aged from its first sighting and dropped once
the row is no longer classified, so a row that cleared and came back starts a new one. The decider
carries the episodes (first seen, acted, escalated), the unrostered alarms it has listed and the
escalations it has out. A pass that
did not look for unrostered beads keeps those episodes and says each listed alarm again.

An escalation is marked only when `source-strand` answers that it escalated, so one that was
withheld (a diagnosis pending, a `starved` lane live again at raise time) or failed is asked again
on the next read (a failed answer wakes the decider a cadence later), and one that is out is not asked twice. An unrostered episode is a retained alarm
rather than mail, listed before it is raised and unlisted once its clear is taken. An episode that
ended unescalated has its diagnosis case closed. The standing episodes are recorded through
`source-strand` whenever they change, because `strand condition` (which `mail tidy` asks) and
`strand report` read them.

A standing finding is read again when an input it reads moves or a time it names arrives: a snooze or deferral ending, a capacity pause ending, an unescalated episode reaching `SPIRA_STRAND_GRACE`, a diagnosis lapsing. A finding that names no time arms none.
