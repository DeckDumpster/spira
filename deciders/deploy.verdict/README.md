# deploy.verdict

Gives each forge tip move a deploy verdict: DEPLOYED (told nowhere), DEPLOY FAILED or NOT LIVE
(each a note to the operator, `operator.note`). A wake asks the forge for one snapshot
(`deploy.verdict.observe`, a request the GitHub program answers: git refs, the repository map,
`deploy.toml` and the Actions runs) and says again what the row holds. From the answer and its
carried state it queues a tip it has not seen, judges each queued commit's deploy run, gives up
on one after `SPIRA_PR_DEPLOY_GIVEUP` seconds, and holds a failed deploy on
`watch/deploy-verdict/<repo>` until a later one succeeds. For the home repo it holds the newest
completed daily acceptance run that did not succeed as `ACCEPTANCE RED` until a later run
succeeds. Its next wake is the earliest give-up still ahead.
