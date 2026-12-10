### `deploy.verdict` (CORE)

**Trigger:** No period: `forge.changed` push and check deliveries, and the give-up time it arms per queued commit

**Reads:** Deploy state after each forge tip move, and the home repository's newest daily acceptance run

**Writes or publishes:** A note to the operator for a failed or not-live deploy (signal plane); condition on `watch/deploy-verdict/<repo>` until a later deploy succeeds

**Library:** `deciders::deploy_verdict` (the decider); `World` and `forge` for the observe

**On failure:** Gives up on a deploy verdict after `SPIRA_PR_DEPLOY_GIVEUP`. A successful deploy is a topic only, never mail.
