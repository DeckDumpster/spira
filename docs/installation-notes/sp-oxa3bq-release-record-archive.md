# Old release records move to `release/machine-archive`

`release` keeps the recent activation records in `$SPIRA_RUN/release/machine/` and moves older ones to
`$SPIRA_RUN/release/machine-archive/`; the first activation after this lands moves the backlog. Nothing is
deleted and there is nothing to do by hand. `release status --json` lists the recent releases and the
current one; name a commit (`release status --json <sha>`) to include an older one. A release built before
this change does not read the archive.
