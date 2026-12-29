A send-back log entry is no longer removed after `SPIRA_SENDBACK_KEEP_DAYS` while an item that names it is open.
Each write that finds an entry that old asks `spira-lc list --live` and `spira-lc fact list`; if either fails, nothing is removed.
A gate's `eject-failure` digest now has a `full output: work logs <entry> trial.out` line.
