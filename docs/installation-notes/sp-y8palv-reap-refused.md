The worktree reapers record each tree they are refused under `<SPIRA_RUN>/reap-refused/`, one file per
tree holding the reason. A tree with a record is not asked for again until the reason changes; deleting
the file makes the next pass ask once more. Nothing to do on upgrade.
