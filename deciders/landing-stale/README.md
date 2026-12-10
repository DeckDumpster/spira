# landing-stale

Asks why Spira is landing nothing. When there is landable work (as `landing-start` reads it), the
landing unit is not running and none has completed for longer than `SPIRA_LAND_STALE`, it asks
`sentinel-pass.ask` with the age and the tail of `landing.log`, and does not ask again within
`SPIRA_LAND_ESCALATE_EVERY`. The runner refuses the ask while an open ask carries the subject.

It runs whatever the world or the release: a stalled landing is the case it exists for. It wakes
when the landing turns stale and when the floor ends. A source that is down asks nothing.
