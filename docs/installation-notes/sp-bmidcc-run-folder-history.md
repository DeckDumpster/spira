# Finished items leave the run folder

After ship-pass records a job as shipped and its raw logs are gone, the job's files move from
`<SPIRA_RUN>/<id>.*` to `<SPIRA_RUN>/history/<id>/`. They stay there until you remove them.
`dwarf transcript`, `dwarf ship-files` and `edda` read them there, and they come back to the run
folder when the item is worked again. A tool of your own that opens `<SPIRA_RUN>/<id>.saga` for a
finished item must look in the history folder too.

Release activation logs are written to `<SPIRA_RUN>/release-logs/`.

An installation with no session lake (`SPIRA_LAKE_URL` empty) ships nothing, so no finished item
with a saga leaves its run folder.

## Move what is already there, once

While no landing round is running:

    dwarf tidy-run --dry-run     # counts by kind, changes nothing
    dwarf tidy-run               # the move; prints the counts and the undo command
    dwarf tidy-run --undo <SPIRA_RUN>/history/moves-<seconds>

It removes `ctx-operator.ptr.*` and `sweep-ops-*`, which nothing reads; undo does not bring those
back. A finished item whose saga is not yet shipped stays, and leaves after ship-pass ships it.

A builder's name is now claimed in `<SPIRA_RUN>/.dwarf-name.<name>`. Builders already running when
this activates have no claim, so a new builder can take one of their names until they finish.
