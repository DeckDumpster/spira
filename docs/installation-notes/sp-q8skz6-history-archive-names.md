# History move: archive file names are claimed per run

A `admin-history move` run now claims its stamp with an exclusive marker file
(`events-<stamp>.run`, removed when the run ends) and refuses to write over any
existing archive file, naming it and cutting nothing. Existing files keep their names.

Could this install have lost archive files? Before this change two runs starting in the
same clock millisecond shared file names and the later overwrote the earlier locally.
Check: runs are only that close when scripted back to back; list `bead-history` and compare
each `events-<millis>-NNNNN` batch against the runs you made. The upload to
`SPIRA_LC_BACKUP_URL` is put-once (`put_new`) and refuses an existing key, so the backup
copy of the first run is intact: a refused upload on a second run is the sign of a
collision. Hand runs minutes apart cannot collide.
