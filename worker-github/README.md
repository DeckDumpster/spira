# worker-github

The worker program that makes the scheduler's GitHub and web reads, and closes out GitHub issues:
`intake.gh.observe` (open issues and their trust answers), `intake.gh_closeout.drain` (the
comment and close of each settled issue, with the store writes and mail of the drain),
`watch.runtime.observe` (the upstream support tables and the pins they judge) and
`deploy.verdict.observe` (deploy and acceptance runs).

`program.json` names the effects it runs. A task requests one by its own name; the scheduler sends
it here as one message and turns the reply into the effect's outcome. A program that is not
running, or answers past the effect's deadline, fails the request naming the program.

Broker publishes, metric pushes and log appends stay in the scheduler.
