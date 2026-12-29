# The stores are backed up every five minutes

- `lc-backup.timer` runs every five minutes instead of twice a day. A run uploads only what changed.
- `spira.lc_backup_max_age` defaults to 3600 seconds. A config file written by an earlier release keeps its own value.
  - Who: the installation's operator, once.
  - What: `spira-config set spira.lc_backup_max_age 3600 <config file>`.
  - If not done: a stopped backup is reported after fourteen hours instead of one.
- `spira-lc admin-ship-drain` uploads the control store's staged changes on a halted installation.
