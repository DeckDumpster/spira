# A forge batch is paged by `spira-forge-batch-undriven`

`spira-round-open-undriven` no longer counts forge batches. The sentinel pushes a new series,
`spira_forge_batch_undriven_since{repo,pr}`, and the new rule `spira-forge-batch-undriven` pages when a
batch is older than 1200s while the repository has no `spira_forge_batch_wait_since` of any wait.

Reload Grafana provisioning and the alert routes. The `sop-round-open-undriven` runbook on the shelf
should gain the forge case: `queue verdict <repo>`, then `queue abandon <repo> --reason <why>` and `queue flush` to re-cut.
