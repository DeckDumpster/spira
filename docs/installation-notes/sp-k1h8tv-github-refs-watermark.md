# GitHub intake wakes on a key of its own

The control store gains `github-refs/watermark`, advanced by `plan stamp --refs` and by lc-serve's own
stamps when a write changes an item's GitHub reference, or the labels or settling of an item that carries
one. `intake.gh` now wakes on it and on `gh-closeout/`, not on `planning/` and `lifecycle/`.

Nobody has to act: the key is created by the first such write, and the release that carries the change
installs the writer and the task together. To check, watch `world.sh scheduler-firings` for `intake.gh`: it
no longer fires on builders' lease renewals. A writer left on an older release would not move the key, and
the intake would then see that writer's changes only on its next issue delivery.
