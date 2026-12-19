# sp-s8zmz4: retired key no longer re-applied; config backups bounded

A release delta no longer writes a key it also lists as removed: a replaced entry for a removed key is
dropped at parse (this release's `spira.runtime_intake_gh_secs`). `spira-config` keeps the newest 20
`<file>.bak.<secs>.<pid>` copies per file and deletes older ones on each write, so an existing backlog
trims itself at the next write.
