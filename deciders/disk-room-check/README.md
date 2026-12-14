# disk-room-check

For each watched filesystem (one per device, named by the first path watched on it), raises
`incident:pressure-disk-free-<path>` while its free share is below `SPIRA_DISK_FLOOR_PCT`.
Each clears once it stops standing.

`source-disk` reads the filesystem of root, the run directory, the build pool
(`SPIRA_DWARF_BUILD_BASE`), the hand-build roots (`SPIRA_HAND_TARGET_ROOTS`), the store's data
directory (`SPIRA_DOLT_DATA`) and `SPIRA_DISK_WATCH_PATHS`. None readable raises and clears
nothing.
