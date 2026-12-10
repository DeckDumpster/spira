# slow-query-check

One incident for every slow shape the lifecycle store's slow-query log has gained since the last
pass, however many statements it slowed. The incident's reference is fixed, so one slow store is one
incident; it names the verdict (WAL pressure, host contention, a pre-work stall, a deadline cut, a
held writer or query-attributable) and lists each shape with its count and its p50 and max times. A
caller whose retry budget ran out and said so in the metrics store is part of the same incident. The
incident is cleared after an hour of passes that saw nothing new.

The log is read by `source-disk`, asked from the offset this check carries, and answers the whole
lines past it with the offset they end at. The metrics store is read by the same message. A log
line the store marks as its own restart's or as run while the content store was unreachable is not
sent. The offset, the metrics mark and the start of the quiet run are the check's carry; the first
pass takes the offset from the file the sentinel pass kept.

`SPIRA_SLOW_QUERY_MS` is the line a slow call is over, as the title says; `SPIRA_METRICS_ENDPOINT`
names the metrics store, and no endpoint reads no spent budgets.
