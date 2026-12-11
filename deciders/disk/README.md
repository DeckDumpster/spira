# disk

Keeps a floor of free space (`SPIRA_DISK_FLOOR_PCT`) on every path in `SPIRA_DISK_PATHS`, the store's data directory and the declared container backend's storage root. A path under the floor is pruned (`target-reap` and the backend's image and volume prunes); the store's RAM-backed directory instead starts its online collection. Every path under the floor is stepped on in a turn; the gap is the percentage points under it. Steps that do not close it are handed to an incident as `reconciler:disk`. Nothing is stepped on while the world is halted or the remedies lane is stopped.
