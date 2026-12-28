# The build pool is owned by the `sweep.pool` task

Leases and releases no longer size, trim or delete anything. The scheduler's new `sweep.pool` task,
run by `worker-housekeeping`, does, on each release and on the disk row's prune. It needs the
scheduler running: without it the pool is never trimmed or evicted.

For the low-space signal, `SPIRA_DISK_PATHS` must name a path on each build base's disk. The task
keeps `SPIRA_DISK_FLOOR_PCT` free on those disks by evicting idle folders, and refuses new folders
(`no room for a new build directory: ...`) when nothing idle is left.

A lease finds idle folders by the `<n>.idle.<nanos>` and `<n>.live` files beside them. Folders from
before this change have neither until the task's first pass marks them (it runs when the scheduler
starts); a lease taken before that starts a new folder.
