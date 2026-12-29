# reflect-judge

Asks for a judgement of a stuck plan. When the claim view calls no plan bead claimable, none is
being worked and some plan bead still owes builder work that is neither deliberately parked nor held by a stop (the
claim view calls it `stopped`, or `blocked` through a chain ending at a `stopped` bead), it requests
`sentinel-pass.reflect` with the stuck bead ids (at most 25), and carries the set it showed.
It judges again only when the stuck set differs or the plan stops being stuck and becomes stuck
again; both show as changed rows on a wake. `SPIRA_SKIP_RECLAIM=1` turns it off. A read that could not be made judges nothing.
