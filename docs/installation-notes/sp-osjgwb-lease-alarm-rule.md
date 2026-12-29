# The lease's alarm is a Grafana rule

Only for an installation with `spira.lease_url` set.

- New alert rule `spira-lease-lacking` over the metric `spira_lease_lacking`, which `lc-serve` pushes every
  minute. It reaches the reader on `alarm/grafana/spira-lease-lacking`.
- Its runbook `sop-alarm-lease-lacking` must be on the shelf.
- The retained topic `alarm/lease` is gone: nothing publishes it. Subscribe to the Grafana alarm instead.
