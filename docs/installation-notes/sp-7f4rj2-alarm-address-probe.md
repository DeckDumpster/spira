With `metrics_alarm_addr = "auto:PORT"`, `spira-metrics-grafana` now posts to the receiver from a container
before it starts, and gives Grafana the routed address or `host.containers.internal`
(`host.docker.internal` on docker), whichever answers. When neither does, the unit fails and its log names
both. An installation that set a literal address only to get round an unreachable `auto` can set it back.
