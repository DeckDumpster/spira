#### `hold-sweep` (CORE)

**Trigger:** A change under `lifecycle/`, `readiness/`, `planning/`, a `spira/` branch ref or a diagnosing agent's verdict file (`locks/lifecycle/`, `history/`, `deliveries/` and `asks/` are looks and wake nothing), or the earliest time it armed for a standing hold

**Reads:** The holds, the open asks, the Concierge's mail about ask-held beads, the mailboxes and the diagnosis verdicts

**Writes or publishes:** Holds, nudges, mail and files for held beads, each an effect the decider asks for; the diagnosis cases; the sweep's events and log

**Library:** `deciders` (`hold-sweep`), `reconciler`

**On failure:** A sweep that cannot read its inputs records that and acts on nothing.
