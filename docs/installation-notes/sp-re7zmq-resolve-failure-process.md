# sp-re7zmq: the config-resolve alarm names the failing process

`spira_config_resolve_failures` gains the labels `program`, `pid`, `parent_program`, `spira_home` and
`spira_toml` (`<unset>` when the variable was not set). The `spira-config-resolve-failed` rule groups by
`program` and `spira_home` too, and its summary prints them. An installation that provisions its own copy
of the rule or a dashboard over this series should add them.
