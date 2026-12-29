- New command `spira-move` in the release. `lc-backup.sh run` now ends with `spira-move ship`, which uploads the
  settings, project list, review records, mail and the Concierge's conversation under `carried/` in
  `spira.lc_backup_url`; a run fails when that upload does. The upload key needs no new right.
- `spira-move arrive --from <old url> --to <new url>` replaces the hand steps of the failover runbook.
- `world start` writes `<run>/world.started`; `spira-move arrive` never replaces the stores of an installation
  that has it.
