### `steward-overruled` (CORE)

**Trigger:** Store change under `facts/`, and the time the oldest counted return leaves the window (`planning/`, `lifecycle/` and `readiness/` are looks and wake nothing)

**Reads:** The `steward-verdict`, `steward-draft-return` and `steward-overrule` facts of the last 30 days, and the repository of each item they are on, from its lifecycle row

**Writes or publishes:** Condition on `watch/steward-overruled/<product>` while a product with 10 or more returns has more than one in ten overruled; it names the overruled returns and says to fix the steward's prompt and the product's brief

**Library:** `decider`

**On failure:** Facts the scheduler could not fetch leave what is held; the next store change reads again.
