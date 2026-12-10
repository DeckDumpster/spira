# pr-stall-check

Finds a certified bead in a repository that lands by pull request whose pull request was never
opened: certified for longer than the stall window, the smaller of `SPIRA_PR_STALL_MINS` and thirty
minutes, with no pull request. It files one incident for each, and clears the incident of a bead
that has since landed, moved on or opened its request.

The certified rows are the store's. Which repository holds each old row's branch, and whether that
repository lands by pull request, come from `source-disk`, asked with the old rows' ids; the held
alarms come with them.
