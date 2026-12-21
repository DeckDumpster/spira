# sp-95nmg3: the in-code stall checks are removed

`watch.transitions` and `landing-stale` are gone; the stall rules page for what they raised. Release
activation clears the retained `watch/transitions/*` messages.

- `run/transitions.log` and the `transitions` row of `spira/watchers` are gone. Delete the old log if
  you like; nothing reads it.
- The keys `spira.transitions_period`, `spira.transitions_heartbeat_bound` and `spira.land_stale` are
  retired. The other `spira.transitions_*` bounds stay.
- The effects `watch.transitions.*` and `sentinel-pass.ask` are removed.
- Nothing pages landing legs that die while rounds still land.
- Loom's factory page still shows the waits and stalls.

To go back, activate the previous release.
