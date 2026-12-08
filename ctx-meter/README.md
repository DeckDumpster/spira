# ctx-meter

What other components share from the retired context meter. It is a library only: it installs no program,
writes no state of its own and reads no configuration.

| Item | Caller | Purpose |
|---|---|---|
| `fmt::dur`, `fmt::local_hhmm` | `cockpit-ops` | A span of minutes as `48m`, `1h20m`, `3d`; an epoch second as local `HH:MM` |
| `files::try_write_by_rename` | `cockpit-ops` | Replace a file by rename, creating its directory, so a reader never sees part of it |
| `transcript::slug` | `spira-runtime`'s transcript archive | The client's project-directory name for a path |
