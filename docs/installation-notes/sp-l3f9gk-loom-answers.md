Set `spira.operator_login` to your tailnet login (what Tailscale serve sends as `Tailscale-User-Login`) to
answer questions from Loom. It is empty after the upgrade, and Loom refuses every answer until it is set.
Loom takes answers only while `spira.loom_addr` is a loopback address, so serve it with `tailscale serve`.
Replies may now carry `X-Spira-Channel`; restart the scheduler with the release so the ask records it.
