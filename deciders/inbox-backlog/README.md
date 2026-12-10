# inbox-backlog

Asks the operator, once, about actionable lines a watcher produced that no reader has taken for
`SPIRA_NOTIFY_AGE` seconds. It reads every active row of the watcher manifest and its overlays as
one `rows` fact of the `source-watchers` program, so a row the operator or the Concierge adds to an
overlay is decided about at the next look with no declaration of its own. A stale row is offered to
`inbox-sop`; what the standard procedures did not handle comes back as verdicts and becomes one
ask, stamped with its fingerprint when the mail is accepted, so a standing backlog is asked about
once and a refused ask is asked again.
