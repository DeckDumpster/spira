# failed-unit

Clears the held alarms that have ended with no detector to say so: a failed unit's once the unit is
no longer listed, one the sweep found ended, and one whose detector is now a Grafana rule. It reads
the `sweep.failed-units` reading of the `source-tower` program each time it wakes, which is at least
every 30 minutes. A unit that stands failed is paged by the `spira-unit-failed` rule.
