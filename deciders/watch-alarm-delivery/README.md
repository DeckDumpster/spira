# watch.alarm_delivery

Whether Grafana can deliver its alarms, judged without Grafana's delivery or the alarm receiver. Each
minute the observe (`worker-host`) reads Grafana's `/metrics` for the webhook posts it has tried and
failed, and runs `metrics-stack.sh probe`: an empty notification posted from the Grafana container to
the address it was given. One condition is held on `watch/alarm-delivery/all`, saying which of these it
is and since when:

- Grafana has not answered for five minutes;
- a post of Grafana's has failed, or every test post has been refused for five minutes.

The posts condition ends once a post, Grafana's own or a test one, has been taken since the last failure
and none has failed for ten minutes. A Grafana that answers again after its outage was told is held the same
way: the notice stands until a post is taken. What Grafana had counted before the first read is not judged. A probe that could not be run shows neither. With
`SPIRA_METRICS_DATA` or `SPIRA_METRICS_GRAFANA_ADDR` empty there is no Grafana to watch.

A receiver that stops is also said by the broker, as `publisher/grafana-alarms` going.
