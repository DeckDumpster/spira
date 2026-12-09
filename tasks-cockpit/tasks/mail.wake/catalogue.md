### `mail.wake` (g)

**Trigger:** `mail.arrived` for a mailbox with a wake command; its own due timer; a sweep at the slowest back-off step; whole row on the signal plane

**Reads:** Each registered mailbox's unread count and age

**Writes or publishes:** Runs the reader's operator-declared wake command through the process port, after a settle window (`SPIRA_MAIL_SETTLE` seconds, or `SPIRA_MAIL_SETTLE_EVENT` when the newest mail is a machine event) so a burst is one wake; a mailbox registered with an empty command is read and never woken; being on the signal plane, the wake runs through a halt

**Library:** `mail`

**On failure:** Retries follow the `SPIRA_MAIL_WAKE_BACKOFF` steps. One retry chain per mailbox survives; the catch-up for unread mail at start resumes a chain a restart forgot.
