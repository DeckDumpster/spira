# deploy-fault-check

Alarms while a landing's release deploy has failed: `land-local` leaves `<queue dir>/<repo>/deploy-fault`
(`<head> <why>`), and while it stands the landed work is not in force. Each standing fault raises
`incident:deploy-fault:<repo>:<head>` (priority 1) with the last attempt's text, every turn; the
intake dedupes. A held alarm whose marker is gone, or whose release the release in force carries,
is cleared; an unreadable marker's alarm is left as it is.

A fault the release in force carries (the head is current, or an ancestor of current) asks
`sentinel-pass.deploy` to clear the marker, the retry stamp and the blind file. Otherwise a retry
is asked at most once per `retry_secs` since the stamp's last attempt at the head: an activation of
the head's built release, else a rebuild. None is asked while a failure stamped under the same
attempt identity stands (the alarm says the retry is refused until an input changes), while an
activation of the head runs in its own unit, or while a unit the rollback failed on too is not
active; once those units are active, such a fault is retried every turn. The retry's answer
decides: an activation clears the marker and the held alarm, a failure replaces the alarm, anything
else raises it with what the attempt said. A pass that cannot tell whether the release in force
carries the head retries nothing.

A replaced alarm is cleared first (`sentinel-pass.alarm` clear) and raised on the clear's answer,
since the intake drops the body of a reference it already holds.

`source-disk` (`deploy.faults`) reads, per queue repository directory: the marker (absent, unread,
or head and why), the retry stamp, whether the head's release is built, the attempt identity, the
mapped checkout, `release status --json` and git ancestry (the standing), the units the rollback
failed on too that are not active, and a live activation unit. It also answers
`SPIRA_DEPLOY_FAULT_RETRY_SECS` (default 1800) and `SPIRA_DEPLOY_FAULT_BUILD_TIMEOUT` (default
1800, at least 1), which it reads from its environment as the sentinel pass did, the release binary,
the release store and the held alarms. It declares no keys.

It carries, per repository, the head and reason last said for a fault whose standing could not be
told (the old `run/deploy-fault-blind.<repo>` file), so a new reason is filed once; and the raises
waiting on the clear of the alarm they replace. The retry stamp stays a file: the runner writes it,
and an activation in its own unit records its failure there.
