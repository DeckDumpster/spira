# Attribution reruns clone only their own ref

The attribution rerun script changed, so the round driver's build contract changed: install a driver of the
controller's release on each round executor, or it is refused as `DRIVER-INCOMPATIBLE`.

`round-vm worker` no longer removes the refs it writes to the mirror in a pass's home; they go with the home.
