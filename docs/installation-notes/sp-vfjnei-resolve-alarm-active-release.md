# sp-vfjnei: the config-resolve alarm pages for the active release only

`spira_config_resolve_failures` gains the label `active_release`: `false` when the failing process's tree
is not the release `current` points to (a builder's, gate's or round's tree, or an incoming release before
activation), `true` otherwise, and `true` whenever `current` cannot be read. The `spira-config-resolve-failed`
rule selects `active_release!="false"`, so a series without the label still pages. An installation that
provisions its own copy of the rule should add the selector.
