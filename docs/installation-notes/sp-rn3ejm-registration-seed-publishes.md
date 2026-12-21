`spira-config repo add` with `--queue local` now runs `queue publish <repo>` after committing its
seed files, and records that commit in `$SPIRA_QUEUE_DIR/<repo>/seed-landing` (logged to
`landing.log` as `QUEUE REGISTRATION_LAND`). The publisher accepts a range holding only that commit
without a bead or a suite pass.
