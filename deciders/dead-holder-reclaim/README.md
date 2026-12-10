# dead-holder-reclaim

Takes back a WORKING row whose holder is gone. A row not held `wait` is stale when its lease ran out
more than `SPIRA_RECLAIM_GRACE_SECS` ago, when it ran out at all and its holder is not alive, or when
the session behind its holder is provably gone. A stale row whose holder is still alive is asked to
stop (`sentinel-pass.stop_holder`) and is not reclaimed in that turn. One whose holder is dead gets one
`HolderDead` event at the version the turn read, a `reclaimed` fact and a note saying why.

Whether a holder is alive and whether a session is gone are published by `source-disk` as
`liveness.read`. A holder it could not tell is left alone, and so is everything when the source does
not answer. `SPIRA_SKIP_RECLAIM=1` turns the decider off. It wakes on `lifecycle/`, at each lease and
grace end it can see, and every two minutes.
