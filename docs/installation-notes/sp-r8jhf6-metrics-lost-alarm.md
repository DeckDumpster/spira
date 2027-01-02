# An alarm for series the metrics store has lost

- New alert rule `spira-metrics-lost`: series of an always-sent metric found over 30 minutes and not over 5.
  It reaches the reader on `alarm/grafana/spira-metrics-lost` once the release's Grafana is started.
- Which metrics it watches is read from the `-no-series` rules when the rules are provisioned.
- Its runbook `sop-alarm-metrics-lost` must be on the shelf, with these two steps in order:
  1. `curl http://127.0.0.1:8428/internal/force_flush`, then query the named metric over 5 minutes again.
  2. If the series are still missing, `systemctl --user restart spira-metrics-vm-prod.service` (the unit of
     the installation's instance).
- The alarm clears 30 minutes after the series were hidden even if they still are, so act when it arrives.
- Series of a label value that stops being sent, as for a repository removed from the registry, raise it
  once for up to 25 minutes; force_flush and restart change nothing then.
