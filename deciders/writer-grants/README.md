# writer-grants

Whether the store's content writer holds the write grants the code needs. Each wake is given the
verdict the store server keeps, as the declared read `writer-grants`, and holds a condition on
`watch/writer-grants/all` for each table the writer lacks grants on (keyed by the table), and one
when the grants cannot be read. A clean verdict clears them.

- Before the server's startup check has run (`checked_at` is null) nothing changes.
- A verdict that carries an error is asked beside the release's waiting record, with a
  `writer-grants.observe` probe carrying the verdict: an activation restarts the content store, so
  while one is under way an unreadable list holds nothing and leaves what stands as it is.
- An unreadable fact, an answer that is not a verdict and a failed probe change nothing.

It wakes on the store's and the activation's topics and files, and re-arms its own wake every
`SPIRA_RUNTIME_WRITER_GRANTS_SECS`.
