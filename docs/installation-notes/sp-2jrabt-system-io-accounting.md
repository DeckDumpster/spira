# Per-unit I/O counts system services once IO accounting is on

The operator runs once, after this release is active: `sudo <release>/bin/spira-install --system-io`. It writes
`/etc/systemd/system.conf.d/spira-io-accounting.conf` (`DefaultIOAccounting=yes`) and re-execs the system
manager. Check: `io` is listed in `/sys/fs/cgroup/system.slice/cgroup.subtree_control`, and the harness cost
dashboard's "system services in the per-unit I/O" reads "counted". Until then no system service appears in
`spira_unit_io_*`.

The unit sampler's totals are now in `$SPIRA_RUN/unit-usage.json`; the `spira_unit_*` totals restart from zero
once, at the first sample. New series: `spira_unit_io_read_bytes`, `spira_unit_system_io_accounted`, and class
`system`. Bytes through a device-mapper or md disk are no longer counted again on the disks under it.
