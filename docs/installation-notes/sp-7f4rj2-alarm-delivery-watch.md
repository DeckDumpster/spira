A new scheduler task, `watch.alarm_delivery`, reads `http://<metrics_grafana_addr>/metrics` each minute
and holds `watch/alarm-delivery/all` while Grafana has been down for five minutes or its posts to the alarm
receiver are failing. Nothing to set. Activation carries it; `spira-sub` subscriptions to `watch/#` hear it.
