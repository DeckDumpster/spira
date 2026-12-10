# watch.off_box

Whether the control store's newest off-box revision has fallen behind. A wake (a store revision,
a change in the ship directory, or the deadline it armed) asks the observe for the ship
directory: the `shipped` marker and its time, the last revlog drain's error and the oldest staged
snapshot. The answer is decided with the store's `ship-status`, a declared fact: the head and the
oldest unshipped revision with when it began waiting. A revision waiting past the shipper's
worst healthy cycle (or past `SPIRA_LC_SHIP_MAX_AGE_SECS` after a refused upload), and a staged
snapshot past `SPIRA_LC_SHIP_SNAPSHOT_SECS`, are each held RED on `watch/off-box/all` until they
clear; a failed observe neither makes nor clears a RED and, blind past the freshness bound, says
CANNOT TELL once. It wakes again at the first moment a condition not yet held could cross.
