# stale-ask-holds

Withdraws an ask hold whose reason has passed. A row held `ask` is withdrawn by one `AskWithdrawn`
event at the version the turn read, and the ask label comes off its bead, when: its reason says an
unmapped repository has no map entry and `source-disk` publishes (`liveness.read`) that the
repository now resolves; or it says a rapid recurrence and the hold is older than
`SPIRA_RECLAIM_GRACE_SECS`; or the hold is that old and no open ask remains for the bead (the bead
or a dependency carries `SPIRA_ASK_LABEL`, or an open ask names it as its work bead). A repository
the source did not tell is taken as unresolved. It decides nothing while the open beads or the
source cannot be read. It wakes on `lifecycle/`, `planning/`, when a hold ages out and every two
minutes.
