# sp-kj4o6f: a passed round waits out a host cause

`release build` and `release verify` exit 75 when a REQUIRED setting is empty or unset on the host.
`queue round land` then leaves the round open and green, and the batcher asks again, at most every ten
minutes, until it lands. No other round of that repository lands meanwhile. The round record carries
`host_wait` (the cause) and `host_wait_since`.

New verb: `release host-settings <tree>` prints the unfilled settings; `queue round open` warns with them.

New Grafana rule `spira-round-land-waiting`, on `spira_round_land_waiting_since{repo,batch,cause}`. An
installation writes the runbook `sop-round-land-waiting` on its own shelf and reloads the alert rules.

`batcher recut` now takes a round that has ended and cuts that round's members and no others.
