# `rebase-stale <bead-id>` exits 4 when it is busy

Who acts: anyone whose own script reads the exit code of `rebase-stale <bead-id> [repo]`.

A held lock or a branch with a live holder now exits 4; it exited 3. Every other "not attempted" still
exits 3, and a missing `queue` or `spira-lc` program now exits 3 where it exited 2 (the red-gate code).

How to check: a caller that treats any exit outside 0 to 2 as "not attempted" needs no change. One that
matches 3 exactly must match 4 too, or it will read a busy branch as an unknown failure.
