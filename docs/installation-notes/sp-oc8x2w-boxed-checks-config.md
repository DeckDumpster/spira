# A boxed session's checks and tests run as configured

- The confined runner of a boxed `work checks` now reads the host's whole `[spira]` table (no other
  table but the repository's own registry entry), so the rows' containers see those values.
  `spira.path` there also carries the box's toolchain, and `spira.test_registry_path` names a copy of
  the host's test registry taken for the run.
- The box's `/etc/gitconfig` holds a test identity and `GIT_CONFIG_SYSTEM` names it, so `work test`
  runs there.
- A boxed `work submit` says on stderr what it is waiting on.
- `dwarf box-drill` runs both checks and submit, which each run the repository's rows: give its caller
  a timeout of an hour or more, or the box is ended mid-command.
