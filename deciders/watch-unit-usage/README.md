# watch.unit_usage

Asks `worker-host` for a sample of every unit's control-group counters, which the program adds to
its running totals per unit class and pushes to the metrics store. It decides nothing. The cgroup
files report no event, so it wakes on a period of sixty seconds; a failed or late sample is not
asked again before the next period.
