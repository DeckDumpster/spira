# inconsistent-rows

Records the lifecycle rows whose holder and state disagree: a WORKING row with no holder, or a
row in a state that gives the holder up (OPEN, READY, REWORK, LANDED, SUPERSEDED, DROPPED, DONE)
that still has one. It detects only. The finding is the decider's carried state, journaled when the
set changes, so a row mended is dropped and a new one shows. Woken by a change under `lifecycle/`,
at most every two minutes.
