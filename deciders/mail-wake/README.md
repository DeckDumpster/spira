# mail.wake

Wakes a registered reader while its mailbox has unread mail. A `mail.arrived` for a registered
mailbox whose reader has a wake command arms that mailbox's look after the settle window (the
event window when the newest mail is a machine `--kind event`), and arming it again replaces the
one waiting, so a burst is one wake. Any other wake, a registered mailbox's files changing or the
boot, looks at every registered mailbox that has no wake in flight. A look asks one observe of the
mailbox's unread count and oldest age; unread mail asks one wake with the reader's command and a
line saying how many, and nothing unread asks nothing. A wake's outcome, whatever it was, arms
the next look after the backoff step for that attempt (the last step repeating) while mail stays
unread. The wakes in flight and the looks waiting are the carry, so a restart resumes the chain.
`src/lib.rs` is the decision; the row's runners in `tasks-cockpit` read the maildir and run the
reader's command.
