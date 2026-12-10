# concierge.ensure

Starts the installed `concierge.service` (`concierge.sh start`) only when the Concierge session is
gone or changed: it has no holder, or the session record, the client settings or the release
`current` link moved, or a holder was replaced. A wake asks one observe of the session record, the
unit manager's answer for the service and the session scope, and the session's reading as
`spira-sub run` answers it. Whether to start, resume or refuse stays `concierge.sh start`'s; a start
that went red is mailed once and not repeated until an input moves. A session that is not reading
its deliveries is mailed once per state in an episode, and asks for another look `CADENCE_MS` on
while it is unconfirmed. The first wake of a task that has never looked waits `FIRST_LOOK_MS`.
`src/lib.rs` is the decision; the row's observe in `tasks-cockpit` reads the files, the units and
the socket.
