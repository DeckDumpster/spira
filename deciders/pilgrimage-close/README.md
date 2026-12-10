# pilgrimage-close

Closes an epic whose every child is over, and says so once. An open epic carrying every label of
`SPIRA_EPIC_LABELS` is complete when it has children and each is in a terminal lifecycle state (a
child with no row counts only when it is not a work bead and its content status is closed). A
complete epic is announced to `SPIRA_DEFAULT_WATCHERS`, else the operator, and closed through
`sentinel-pass.pilgrimage_close`, which tells every subscriber first and leaves the epic open when
one cannot be reached. It is asked for once: the epic is carried as announced until it grows again
or its close fails, and then it is asked for again. A child with a live push-mode branch that its
row does not call LANDED defers the close; the branches arrive as the `push-branches.read` fact of
`source-disk`. The children of each open epic are read by parent, closed ones included, which the open list
leaves out; their terminal rows are then read by id. Both reads are asked for from what the last
turn saw, so a new epic is decided two turns after it first shows.
