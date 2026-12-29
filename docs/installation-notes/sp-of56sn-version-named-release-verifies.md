# A release named by version is verified

- `release verify spira-<version>` checks the programs its MANIFEST lists, nothing else, and records nothing. A release named by commit is verified as before.
- When `watch.skew`'s verify fails, the program's own error is appended to `skew-refresh.log` in the run directory, and the `spira-release-verify-failed` summary says so.
