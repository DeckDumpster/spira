### `mail.wake` (g)

**Trigger:** `mail.arrived` for a mailbox with a wake command; the look it armed for the end of a settle window or a back-off step; a change to a registered mailbox's `new` or `cur`, which looks at every mailbox; whole row on the signal plane

**Reads:** Each registered mailbox's unread count and age

**Writes or publishes:** Runs the reader's operator-declared wake command through the process port, after a settle window (`SPIRA_MAIL_SETTLE` seconds, or `SPIRA_MAIL_SETTLE_EVENT` when the newest mail is a machine event) so a burst is one wake; a mailbox registered with an empty command is read and never woken; being on the signal plane, the wake runs through a halt

**Library:** `mail`

**On failure:** Retries follow the `SPIRA_MAIL_WAKE_BACKOFF` steps. One retry chain per mailbox, carried with the wakes in flight, so a restart resumes it and a mailbox with a wake in flight is not woken again.
