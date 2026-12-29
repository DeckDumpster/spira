`repo-contract check`'s `landing` clause now matches `spira.forge_workflows` against each workflow's own
`name:` (or its file name, such as `gate.yml`; the bare file stem no longer counts), and also checks
`queue.local` repositories that publish by pull request. Run `repo-contract check --all`: a repository it
now reports cannot have beads filed against it until its name is set.
