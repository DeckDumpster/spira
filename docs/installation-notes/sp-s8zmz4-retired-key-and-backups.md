# sp-s8zmz4: retired key no longer re-applied; config backups bounded

The release delta no longer replaces `spira.runtime_intake_gh_secs`, which it also removes, and a
delta naming a key as both replaced and removed is refused. `spira-config` keeps the newest 20
`<file>.bak.<secs>.<pid>` copies per file and deletes older ones on each write, so an existing backlog
trims itself at the next write.
