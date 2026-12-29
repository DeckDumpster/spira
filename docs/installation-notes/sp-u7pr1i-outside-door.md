# Changes outside Spira go through `spira-config outside`

- New command: `spira-config outside [--within SECS] <program> [args...]`. It runs the program
  for at most 60 seconds and exits 124 when it had to kill it.
- `wiki-commit.sh` and `release.sh` call it, so the `spira-config` on their `PATH` must be of
  this release.
- Every push and GitHub write is now stopped at 60 seconds or less; `GH_TIMEOUT` and
  `SPIRA_GH_TIMEOUT` no longer lift a write above that. Reads are unchanged.
