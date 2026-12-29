# sp-9vj2h7: Heimdall is deleted; a stopped broker shows on the ops pane and Loom

An install stops, disables and removes `spira-heimdall-watch-<instance>.service`. The `spira-heimdall`
program is gone. Activation (`incident clear-retired`) clears the retained `alarm/<key>` topics it
published, drops its `conditions/heimdall/*` rows and removes `heimdall.state.json` and
`heimdall.alerts.json` from the run directory.

Nothing sends word of a stopped broker. The ops pane and Loom's overview name it on their PROGRAMS line.

`sentinel-stale`, `gate-red-streak`, `gate-noverdict-streak`, `gate-cold-streak`, `builder-still`,
`facts-unavailable` and `broker-down` are no longer raised.

`spira-lc condition` requires `--owner`, and has a `drop` verb. The claim readiness alert is owned by
`claim`.

Configuration keys no longer read: `spira.heimdall_broker_secs`, `heimdall_clear`, `heimdall_cold_streak`,
`heimdall_confirm`, `heimdall_facts_secs`, `heimdall_noverdict_streak`, `heimdall_pass_stale`,
`heimdall_red_streak`, `heimdall_refresh` and `heimdall_sight_secs`. `SPIRA_HEIMDALL_STILL_SECS` stays: it
sets a builder command's silence bound.
