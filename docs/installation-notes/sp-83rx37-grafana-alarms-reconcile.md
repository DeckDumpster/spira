# sp-83rx37: the alarm receiver reads Grafana's rule state

`incident grafana-alarms` now reads `SPIRA_METRICS_GRAFANA_ADDR` and `<SPIRA_METRICS_DATA>/grafana.credential`
(the admin login `metrics-stack.sh` creates) and, at start and every minute, clears each held alarm whose rule
Grafana no longer lists, or has evaluated and does not report firing. An empty address turns the read off.
