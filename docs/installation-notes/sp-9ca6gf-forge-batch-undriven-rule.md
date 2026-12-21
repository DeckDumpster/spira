# A forge batch is paged by `spira-forge-batch-undriven`

`spira-round-open-undriven` no longer counts forge batches. The sentinel pushes a new series,
`spira_forge_batch_undriven_since{repo,pr}`, and the new rule `spira-forge-batch-undriven` pages when a
batch is older than 1200s while the repository has no `spira_forge_batch_wait_since` of wait `ci_run`,
`hand_ci_run`, `auto_merge` or `verdict`. The last two labels are new: `hand_ci_run` is the pending CI run
of a hand-held batch, and `verdict` a concluded check. A halted world pushes no forge batch.

Reload Grafana provisioning and the alert routes. The shelf needs a `sop-forge-batch-undriven` runbook
whose `MATCH` is `FORGE BATCH [^ ]+ UNDRIVEN` and which says how to re-cut or settle a forge batch.
