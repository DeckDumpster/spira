# watch.dwarf_usage

Asks `worker-host` for a sample of every live dwarf's control-group counters, which the program
pushes to the metrics store as one gauge per series. It decides nothing: nothing admits,
throttles or stops a dwarf on what it measures. The cgroup files report no event, so it wakes on
a period, `SPIRA_RUNTIME_DWARF_USAGE_SECS`; a failed or late sample is not asked again before the
next period.
