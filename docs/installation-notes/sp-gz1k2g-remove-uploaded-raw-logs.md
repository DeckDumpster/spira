- **`dwarf ship-pass` now deletes a raw log from the run folder once its trimmed copy is confirmed in the lake.**
  - Who: the operator of a box with `SPIRA_LAKE_URL` set.
  - The pass reads each object's size back from the bucket with the lake reader's key, so
    `SPIRA_LAKE_READ_URL` (and for `s3://`, `SPIRA_LAKE_READ_REGION` and `SPIRA_LAKE_READ_KEY_FILE`) must be set
    on the unit that runs it. Unset, every raw log is kept as `bucket unreadable`.
  - A `<job>.log` or `<job>.review-N.jsonl` goes only when its job's row is terminal, it has a saga, and every
    attempt in it is at its key with the expected size. Sagas are never removed. Removed names are listed in
    `<run>/ship/removed`, which the cockpit's landing funnel reads so its counts do not change.
  - Check: the pass ends with `raw logs removed N, kept M (reason n, ...)`, and each kept log is named.
  - If not done: raw logs stay on disk, as before.
