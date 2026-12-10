# dolt-drop-check

Files one incident while Dolt is dropping client connections in a burst: a minute among the last
`window` minutes with at least `per_min` "client connection went away" or "connection was closed"
warnings in its log. A warning stamped while the release component records an activation restarting
units is the restart's and is not counted. The incident stands until a pass finds no burst.

`source-disk` reads the log's last four mebibytes and answers each drop warning's time and minute,
the activation spans, the two limits (`SPIRA_DOLT_DROP_WINDOW_MINS`, `SPIRA_DOLT_DROP_PER_MIN`,
which the program reads from its environment as the sentinel pass did) and the held alarms. No log
reads as nothing to decide.
