- **Old raw logs are converted to sagas by a new command, and the shipping pass uploads them in batches.**
  - Who: the operator, once shipping is configured: run `dwarf convert-logs`. It writes `<job>.saga` beside
    each session log that has none and lists the session in `<run>/ship/old`; it prints the logs it could
    not convert (shipped as trimmed logs only) and the totals. Nothing is deleted. A second run writes nothing.
  - One pass uploads at most 100 old jobs; sessions that ended since are not counted against it. The
    bound is not a setting.
  - Check: `dwarf convert-logs` ends with `converted N, not converted M`; later `dwarf ship-pass` runs
    drain the old jobs until a pass uploads nothing.
  - If not done: old sessions stay on the machine only. Shipping itself stays off until `SPIRA_LAKE_URL` is set.
