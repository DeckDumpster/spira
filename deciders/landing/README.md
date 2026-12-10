# landing

The pull-request landing pass. Each wake (a change under `lifecycle/` or `planning/`, the
repository map, a ref, a pull request delivery or `landing.wanted`) asks the observe what git, the
forge and the holders say of every `spira/*` branch of the repositories that land by pull request.
The lifecycle rows and content of the beads those branches name are declared facts, read for the
ids the carry names: an answer naming a bead the carry does not yet ask for carries the ids and
asks again.

A branch whose bead is handed on is rebased, confined and force-pushed, and its pull request
opened and armed, one request at a time as each answer comes; a conflict or a confine violation
reopens the bead, a pull request refreshed `SPIRA_PR_REFRESH_MAX` times asks the Concierge, and a
merged pull request or content already on the base is recorded. A request that ended with no
answer (lost at a restart, or shadowed) leaves its branch's leg to be started again by the next
look; one that failed or timed out wakes the decider again a cadence later. `src/lib.rs` is the
decision; the observe and the requests are run by `worker-git`.
