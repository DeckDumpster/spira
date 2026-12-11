# mail.tidy

Moves settled mail out of the operator mailbox into its archive. A wake (a change under
`planning/`, a message arriving, moving or leaving, or the soonest freshness expiry, at least
`SPIRA_RUNTIME_MAIL_TIDY_SECS` apart) asks `worker-housekeeping` to read the mailbox: each message's
headers and, for a read alarm, whether its sender still raises the condition. The open asks, the
closed asks and a positive control reach the decider as declared facts. A message is kept iff it
is the first copy of its subject and (its bead is an open ask, or it is a read alarm whose
condition stands, or it is neither a read digest nor a read alarm and it is fresh and its bead is
not closed). Everything else is archived as one batched request keyed by the batch, so the same
batch is the same request. A refused snapshot, an unconfigured store or label, or facts that could
not be read decide nothing. `src/lib.rs` is the decision; the runners are in `worker-housekeeping`.
