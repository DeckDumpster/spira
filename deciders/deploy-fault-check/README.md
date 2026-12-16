# deploy-fault-check

Retries the deploy of a landing whose release was not activated: `land-local` leaves
`<queue dir>/<repo>/deploy-fault` (`<head> <why>`), and while it stands the landed work is not in
force. The Grafana release rules report the fault; this check only repairs it.

A fault the release in force carries (the head is current, or an ancestor of current) asks
`sentinel-pass.deploy` to clear the marker, the retry stamp and the blind file. Otherwise a retry
is asked at most once per `retry_secs` since the stamp's last attempt at the head: an activation of
the head's built release, else a rebuild. None is asked while a failure stamped under the same
attempt identity stands (until an input changes), while an activation of the head runs in its own
unit, or while a unit the rollback failed on too is not active; once those units are active, such a
fault is retried every turn. An activated retry clears the marker. A pass that cannot tell whether
the release in force carries the head retries nothing.

`source-disk` (`deploy.faults`) reads, per queue repository directory: the marker (absent, unread,
or head and why), the retry stamp, whether the head's release is built, the attempt identity, the
mapped checkout, `release status --json` and git ancestry (the standing), the units the rollback
failed on too that are not active, and a live activation unit. It also answers
`SPIRA_DEPLOY_FAULT_RETRY_SECS` (default 1800) and `SPIRA_DEPLOY_FAULT_BUILD_TIMEOUT` (default
1800, at least 1), which it reads from its environment as the sentinel pass did, the release binary,
and the release store. It declares no keys.

It carries nothing between turns. The retry stamp is a file: the runner writes it, and an activation
in its own unit records its failure there.
