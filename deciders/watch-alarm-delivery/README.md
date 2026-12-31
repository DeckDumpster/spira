# watch.alarm_delivery

Whether Grafana can deliver its alarms, judged without Grafana's delivery or the alarm receiver. Each
minute the observe (`worker-host`) reads Grafana's `/metrics` for the webhook posts it has tried and
failed. One condition is held on `watch/alarm-delivery/all`, saying which of these it is and since when:

- Grafana has not answered for five minutes;
- a post has failed.

The posts condition ends once a post has been taken since the last failure and none has failed for ten
minutes. A Grafana that answers again but has posted nothing keeps it: nothing yet shows that delivery
works, so it can stand until the next alarm is posted. With `SPIRA_METRICS_DATA` or
`SPIRA_METRICS_GRAFANA_ADDR` empty there is no Grafana to watch.

A receiver that stops is also said by the broker, as `publisher/grafana-alarms` going.
