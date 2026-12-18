# sp-y1b894: the unlanded-round page follows the landing, not the clock

The land effect now writes a `land` record into its round's progress (`step`, `at`, `due_s`, and
while it waits on the queue lock, `wait` with the holder taken from the lock file's own record and
since when), every ten seconds and on change; it marks `ended` when it returns without landing.

`watch.throughput` pages a GREEN round past `SPIRA_THROUGHPUT_PASSED_GRACE` only when no land
record exists, the record is `ended`, or it has been silent past its `due_s`. A refusal still
pages at once. No key, verb or unit changes; the batcher and the watcher are restarted by the
activation. A round landed by an older batcher has no record and pages as before.
