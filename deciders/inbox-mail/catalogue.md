#### `inbox-mail` (CORE)

**Trigger:** No period. A change under `SPIRA_MAIL`, or the moment a mailbox's oldest unread message reaches `SPIRA_MAIL_UNREAD_AGE`

**Reads:** The reader mailboxes' fingerprint and due times, from the `mail` fact of `source-watchers`

**Writes or publishes:** The mail check, which mails the operator itself, when the fingerprint moved since the last successful check or a due time passed after it

**Library:** `deciders` (the decision); `source-watchers` (the read and the check)

**On failure:** A check that could not run leaves the carry as it was, so the next look asks again. A program that exited or did not answer in 5 s fails that message by name.
