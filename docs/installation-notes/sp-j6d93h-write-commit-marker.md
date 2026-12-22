# sp-j6d93h: a write cut at its COMMIT is confirmed by a marker row

- Every write transaction spira-lc makes now also writes one row to the beads database's `local_metadata` table, keyed `spira-write:<token>`, so a connection cut at COMMIT can be answered by asking the store whether the row is there. Rows older than a day are deleted by the next write. Nothing to provision: the writer already holds the grants. A store with no `local_metadata` table writes no marker, and a cut at COMMIT there is still "cannot tell".
- A connection cut before COMMIT, or during the login, is now answered as the store refusing: the client waits for the store inside its restart bound and sends the write again.
