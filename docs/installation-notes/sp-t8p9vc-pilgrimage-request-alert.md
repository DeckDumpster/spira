# A walk request that is not sent raises an alarm

- New alert rule `spira-pilgrimage-request-unsent` over the metric `spira_pilgrimage_request_refused`, which the
  scheduler's pass pushes at each try. It reaches the reader on `alarm/grafana/spira-pilgrimage-request-unsent`.
- Its runbook `sop-alarm-pilgrimage-request-unsent` must be on the shelf.
