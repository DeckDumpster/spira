# sp-9vj2h7: no outside monitor, and no escalation route

Grafana posts every alarm to the bus only. The `spira-alert-path-alive` and `spira-concierge-reading`
rules, their contact points, the `spira-escalation` contact point and route, and the
`spira_escalate_after` rule label are gone. Nothing outside the machine is told when the alert path
dies, when the Concierge stops reading, or when an alarm stays firing. Checks an outside service holds for
those addresses will report silence once; delete them there.

Configuration keys no longer read: `spira.metrics_alert_path_ping_url`,
`spira.metrics_concierge_reading_ping_url` and `spira.metrics_escalation_url`. `spira-config init` no
longer asks for them, and its `--profile` flag, whose only use was to leave them out, is gone: drop it
from any provisioning command that passes it.
