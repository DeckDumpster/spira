#### `watch.alarm_delivery` (e)

**Trigger:** 60 s

**Reads:** Grafana's `/metrics`: the notification requests it has made and failed, and a test post from its container, through `worker-host`

**Writes or publishes:** Condition on `watch/alarm-delivery/all` while Grafana has been down for five minutes or its posts fail

**Library:** `deciders` (the decision); `worker-host` (the read)

**On failure:** A read that failed decides nothing. With no metrics store or Grafana address configured there is nothing to watch.
