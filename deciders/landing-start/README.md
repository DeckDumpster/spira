# landing-start

Starts the landing leg. It asks `sentinel-pass.landing_start` (whose runner stays under
`sentinel-pass`) with the pinned `SPIRA_LAND_MAXSEC`, `SPIRA_LANDING_LOG_CAP_MB` and
`SPIRA_LANDING_LOG_KEEP` when there is landable work, the landing unit is neither active nor
activating, the world is neither halted nor draining and the release is not skewed.

Work is landable when a row is SUBMITTED, CERTIFIED or IN_DELIVERY, when the live rows cannot be
read, or when a REWORK item's red was judged under a deny list no longer in force. The rows are
read through the store; the unit, the world flags, the skew and the rejudge view are the `landing.read`
fact of `source-disk`. A source that is down starts nothing.

Woken by a change under `lifecycle/`, by the end of the landing unit, by a change to either world
flag and at the next deny-list expiry; at most every two minutes.
