A new scheduler task, `watch.alarm_delivery`, reads `http://<metrics_grafana_addr>/metrics` each minute and
runs `metrics-stack.sh probe`, a new verb that posts an empty notification from the Grafana container to the
address Grafana was given. It holds `watch/alarm-delivery/all` while Grafana has been down for five minutes or
posts to the alarm receiver are failing. Nothing to set. Activation carries it; `spira-sub` subscriptions to
`watch/#` hear it.
