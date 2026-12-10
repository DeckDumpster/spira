# takeover-end

Ends a takeover whose owner is gone. A row reserved for a directed claim by a session that
`source-disk` publishes as gone (`liveness.read`) gets one `TakeoverEnd` event naming that owner, at
the version the turn read, and a note saying the bead is open to undirected claims again. An owner
the source could not tell is left alone, and so is everything when it does not answer.
`SPIRA_SKIP_RECLAIM=1` turns the decider off. It wakes on `lifecycle/` and every two minutes.
