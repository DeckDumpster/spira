### `cockpit` (CORE)

**Trigger:** Its own wake at the reconciler backstop

**Reads:** `source-host.cockpit.read`: the down stamp, the server, the sessions, the dashboard panes' tags and the hooks

**Writes or publishes:** `host.cockpit.rebuild` or `host.cockpit.ensure`, run by `source-host`; an incident `reconciler:cockpit`

**Library:** `decider`

**On failure:** A reading `source-host` did not answer is handed to an incident `reconciler:cockpit` once it has stood past `SPIRA_RECONCILER_GRACE_SECS`; the next wake reads again.
