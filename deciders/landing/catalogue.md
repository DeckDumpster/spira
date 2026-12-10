### `landing` (CORE)

**Trigger:** No period; woken by `lifecycle/`, `planning/`, the repository map, ref messages and a `pull_request` delivery (`deliveries/`, `readiness/` and `locks/lifecycle/` are looks and wake nothing); 90 s minimum gap, and a wake a cadence later after a failed request

**Reads:** The lifecycle rows and content of the beads the carry names, as facts; per repository whose land mode is `pr`, each `spira/*` branch's pull request, base and holder, as the observe's answer

**Writes or publishes:** Rebases, confines and force-pushes the branch; opens the pull request and enables auto-merge; records merged, closed or content-on-base deliveries; reopens the bead; asks the Concierge when a pull request keeps falling behind

**Library:** `decider` (`worker-git` runs the observe and the requests)

**On failure:** A delivery whose change is not in force on the base is a failed request. A force push refuses on a lease mismatch. An ask is refused while one with the same subject is open.
