The scheduler now reads every completed GitHub Actions run of a registered repository, not only
dispatched and pushed ones, and pushes its per-tier times to `SPIRA_METRICS_ENDPOINT` as
`spira_ci_tier_seconds`, or `spira_ci_timings_missing` for a workflow that uploads a `ci-timings`
artifact and did not for that run. The "Spira site CI" dashboard shows both. No configuration
changes. The GitHub App needs read access to Actions (artifacts) and repository contents.
