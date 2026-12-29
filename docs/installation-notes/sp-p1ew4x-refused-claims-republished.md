# The scheduler publishes readiness through `republish-dependents`

- `sentinel-call` now declares the `store.call` effect and asks for `republish-dependents` when the claim
  view marks an item. `spira-lc claimable` adds `"republish": <revision judged at>` to such an item.
- `spira-claim bulk-ready-by-rune` takes `--no-publish`, which the scheduler's observe passes.
- Nothing to do on upgrade.
