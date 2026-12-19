# sp-6eeofx: `spira-lc list --ids -` and `content list --id -` read the ids from stdin

`spira-lc list --ids -` and `spira-lc content list … --id -` take the id list from stdin, as `plan`
already did. `dwarf ship-pass` uses them, so the `dwarf` and `spira-lc` of a release must be updated
together: a new `dwarf` against an older `spira-lc` reads the literal `-` as an id and finds no jobs.
The argument forms are unchanged.
