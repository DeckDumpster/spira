# sp-yayguq: a certified item waiting on a full set of open rounds does not page

`lc-serve` pushes `spira_lifecycle_rounds_open{repo}`, and `spira-lifecycle-edge-stalled` excuses
`CERTIFIED→IN_DELIVERY` while it is at `SPIRA_ROUND_MAX_OPEN`, which the alert bounds file now
renders. Restart `lc-serve` and reload the rules together.
