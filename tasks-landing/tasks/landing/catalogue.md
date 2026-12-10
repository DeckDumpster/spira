### `landing` (a)

**Trigger:** No period; woken by `lifecycle/`, `planning/`, `spira/` branch files and a `pull_request` delivery (`deliveries/`, `readiness/` and `locks/lifecycle/` are looks and wake nothing); 90 s minimum gap and retry after a failed effect

**Reads:** Per repository whose land mode is `pr` (this task is `landing-pass --pass`; the gated landing pass of the other modes, `landing-pass land`, is started by the `landing-start` decider): `spira/*` branches whose bead is handed on, and each pull request's state

**Writes or publishes:** Rebases, confines and force-pushes the branch; opens the pull request and enables auto-merge; records merged, closed or content-on-base deliveries; reopens, notes, requeues; asks the Concierge when a rebase is refused or loops

**Library:** `landing-pass`, `forge`, `hel`

**On failure:** A delivery whose change is not in force on the base is an effect error. A force push refuses on a lease mismatch. A rebase refuses under a live holder. An ask is refused while one with the same subject is open.
