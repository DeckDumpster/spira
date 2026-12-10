# czar-outcome-check

Verifies that czar-trigger beads are handled, and that the condition each fired for stayed cleared
after the czar closed it: a czar closing a bead is evidence it ran, not that the fault ended. A
trigger bead the czar has not handed on for `SPIRA_CZAR_UNCLAIMED_MINS` minutes files an
"unclaimed" incident. A bead the czar closed more than `SPIRA_CZAR_OUTCOME_MINS` minutes ago, with a
newer bead of the same class filed after its closure, files a "not cleared" incident. An incident
whose condition has ended is cleared.

The trigger beads are the store's: the label's open beads, those closed inside
`SPIRA_CZAR_OUTCOME_LOOKBACK_HOURS`, and each one's lifecycle state. The label, the window's start
and the ids to look up are not known when the reads are declared, so the check keeps them in its
carry, sets them on its first wake and on each hour's turn, and decides on the wake after, a second
later. The held alarms come from `source-disk`.

The lifecycle list takes at most a hundred ids a call, so the check declares five state reads and
reads the newest five hundred trigger beads' states; one older than that reads as having no state and
is left alone.
