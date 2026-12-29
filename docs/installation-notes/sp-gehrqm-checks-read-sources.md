`doctor` and `release verify` no longer read `spira/deps.toml`.

- `doctor` expects every program the release's workspace declares, so it can name a missing one it did not
  check before.
- `doctor` warns for any program in `spira-env`'s `bin/` that another copy shadows on `PATH`.
- `release verify` builds the release's flake and no longer looks up programs on `PATH` or checks minimum
  versions.
- `spira_require` (`spira-config deps require`) names the missing program and the `PATH`, without a purpose.
