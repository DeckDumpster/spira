# A boxed session's checks and tests run as configured

- The confined runner of a boxed `work checks` now reads the host's whole `[spira]` table (no other
  table but the repository's own registry entry), so the rows' containers see those values.
  `spira.path` there also carries the box's toolchain, and `spira.test_registry_path` names a copy of
  the host's test registry taken for the run.
- The box's `/etc/gitconfig` holds a test identity and `GIT_CONFIG_SYSTEM` names it, so `work test`
  runs there.
- A boxed `work checks` and `work submit` say on stderr what they are waiting on.
- `dwarf box-drill` runs the repository's rows twice (`checks`, then `submit`), so its box may now run
  for four hours. Give its caller a timeout to match, or the box is ended mid-command.
