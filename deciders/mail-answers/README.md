# mail.answers

Applies each reply to the beads its original mail named: notes the answer, closes the ask, lifts
the work bead's hold and records the answer. A wake or a delivery asks one probe, which reads the
unread mail of each reader's mailbox and, on a wake, the replies still owed with the reply
ledger. Each step the ledger has not recorded is asked once; its answer is recorded in the
ledger by the next request, so a step the ledger holds is not asked again and a failed step is
asked again a cadence later, until it has failed too often and is reported. The retained mailbox
topics follow the unread mail. `src/lib.rs` is the decision; the
program's runners in `worker-surfaces` read the maildir and the ledger and call the store.
