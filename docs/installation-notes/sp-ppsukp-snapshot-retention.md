# Control store snapshots move to new keys, and expire by the bucket's rule

The upload now puts the kind ahead of `spira.lc_backup_url`'s prefix:
`<kind>/<prefix>/...`, with `<kind>` one of `hourly`, `hourly-chain`, `daily`, `daily-chain` and `latest`.

Before the release:

- **Upload key.** It needs `s3:PutObject` on `<bucket>/hourly/*`, `hourly-chain/*`, `daily/*`,
  `daily-chain/*` and `latest/*`. Uploads are refused until its policy reaches them.
- **Restore commands.** The old download commands no longer fetch new snapshots; use
  [the new ones](../operating.md#restoring-the-control-store-from-its-off-box-backup).

Retention is `infra/backup-retention/`, applied by the bucket's owner. A bucket has one lifecycle
configuration: applying it replaces every rule there, so compare the plan first. `old_prefixes` names the
prefixes used before this change; name one only after a `latest/` snapshot covers it.
