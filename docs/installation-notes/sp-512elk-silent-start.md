# A session that writes no first line is started again

A launched agent has 60 s to write its first line. Past it the process is ended and started again,
on another sign-in when one is free, at most twice, with no attempt charged. Each silent start is
noted on the item with its stderr and the processes it left.

A mender's failure is now picked up (`spira-lc mending pickup`) by the harness at the agent's first
line, so `SPIRA_MENDER_DEADLINE_SECS` runs from that line. `work mender start` still works and
succeeds on a row already picked up. A round reads the mender item's claim: a failure taken and
silent is worded `taken at <time>, silent since`, and its pickup bound runs from the claim.
