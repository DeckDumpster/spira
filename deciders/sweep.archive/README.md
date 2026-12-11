# sweep.archive

Archives the session transcripts. A wake asks `worker-housekeeping` which transcripts were written
or found since they were last archived and which retired worktrees' project directories remain.
Each transcript with no index record, a size or mtime that moved, or no body is stored, one request
at a time so the host pool never holds the pass; the index is asked for when the last store has
ended, or at once when the observe finds rows no index pass has merged and nothing to store. At
most `PASS_MAX` transcripts are named a pass, and an index that ends a pass that left some wakes
the task again at once. A retired directory every transcript of which is archived and none touched
within `SPIRA_TOKEN_WINDOW_H` is named, at most `RECLAIM_PASS_MAX` a pass, for the reclaim. The
carry (the rels in flight, the queue, the index's staleness) is journaled; that more remain is not.
`src/lib.rs` is the decision; the runners are in `worker-housekeeping`.
