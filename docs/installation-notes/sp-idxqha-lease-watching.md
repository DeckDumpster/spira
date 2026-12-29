# The active-installation lease, only watching

- New keys `spira.lease_url` and `spira.lease_key_file`, both empty by default. Empty changes nothing.
  Set, `lc-serve` holds the lease and logs to `<run>/lease.log` what it would have refused; it refuses nothing.
- New verbs: `spira-lc lease show | acquire [--force --why W] | release | check`, and `lc-backup.sh complete`.
- New files in the run directory: `installation-id` (this installation's id; never copy it to another),
  `lease-holding.json` and `lease.log`.
- To turn it on: see "The active-installation lease" in `docs/operating.md`.
