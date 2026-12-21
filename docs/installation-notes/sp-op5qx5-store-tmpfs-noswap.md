# A RAM-backed bead store is mounted with `noswap`

Only where `SPIRA_DOLT_DATA` is a tmpfs. As root, add `noswap` to that mount's `/etc/fstab` line and reboot.
A remount is refused. Kernel 6.4 or later is needed. Until then `doctor` warns that the store can be
swapped out.

Without a reboot: halt the world, stop `dolt-persist.service` and `dolt-beads.service` (the stop's offline
pass saves the store to `SPIRA_DOLT_DURABLE`; `dolt-beads.service` says how to lift `RefuseManualStop`),
unmount and mount the directory again, then start both. The start restores the store from the durable copy.

Then restart the store and read the panel "content store: restart to first answer" on the "restart
downtime" dashboard.
