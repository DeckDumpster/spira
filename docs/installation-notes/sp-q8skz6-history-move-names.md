# A history move never reuses another run's file names

`admin-history move` now claims its stamp by creating `events-<stamp>.run` exclusively in the
archive directory (removed when the run ends) and refuses to write over any existing
`events-<stamp>-NNNNN.{jsonl.z,beads}` file, stopping before the cut. Existing files keep their names.

To tell whether an install lost archive files to an earlier same-millisecond collision: the upload to
`SPIRA_LC_BACKUP_URL` refuses a key that exists, so the backup holds each name's first write. List the
backup and the directory; any `events-<stamp>-NNNNN` whose stamp is shared by two runs, or whose rows
are missing from `admin-history show`, is a loss. Runs minutes apart cannot collide, so an install
that only moved by hand at intervals lost nothing.
