# recompute-blocked

Asks for the stale blocked flags of a starved plan to be recomputed. The plan is starved when the
claim view calls none of its beads claimable, none is being worked and some plan bead still owes
builder work. It requests `sentinel-pass.recompute_blocked` once for each change of
`(ready, working, open)` while the plan stays starved, and forgets the input when the plan is no
longer starved, so a plan that starves again is asked for again. `SPIRA_SKIP_RECLAIM=1` turns it
off. A plan count the claim view could not give decides nothing.
