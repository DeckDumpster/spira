# The active-installation lease is enforced

Only for an installation with `spira.lease_url` set; empty changes nothing.

- Without the lease, `lc-serve` refuses changes to work, outside changes are refused and the scheduler holds
  its work effects. `lc-serve` down refuses every outside change.
- Before upgrading, hold the lease: `spira-lc lease show`, or `spira-lc lease acquire` (`--force --why <why>`
  the first time). Restart `lc-serve` and `spira-runtime` together.
- `world start` now takes the lease first and waits for it. `lease release` waits out outside changes still
  running. New verb: `spira-lc lease status`. New retained topic: `alarm/lease`.
- `lease.log` lines now say `refused …`, where they said `would refuse …`.
