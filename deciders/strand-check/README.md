# strand-check

Strand answers why work is not moving. `source-strand` classifies every partition into rows — a kind,
the bead or `-` it is about, a disposition (`act`, `escalate`, `info`), a detail and an action — and
this decider runs the one mechanical fix, `content recompute-blocked` for a `stale-blocked` row, once
in each episode. It escalates and alarms about nothing; a retained alarm an earlier release raised is cleared (`strand.alarm`) until the clear is taken.

An episode is one row standing continuously; it is aged from its first sighting and dropped once
the row is no longer classified, so a row that cleared and came back starts a new one. The decider
carries the episodes (first seen, acted) and records them through `source-strand` whenever they
change, because `strand condition` and `strand report` read them.

A standing finding is read again when an input it reads moves or a time it names arrives: a snooze
or deferral ending. A finding that names no time arms none.
