### `mail.tidy` (c)

**Trigger:** A change under `planning/`, a message arriving, moving or leaving the mailbox, or the soonest freshness expiry of an unread or urgent message; at least `SPIRA_RUNTIME_MAIL_TIDY_SECS` apart

**Reads:** The open ask-labelled beads and a positive control from the control store, as declared facts; the status of each bead a fresh message names, one `content show` apiece, in `worker-housekeeping`; the operator mailbox, in `worker-housekeeping`

**Writes or publishes:** Moves settled messages into the mailbox's archive

**Library:** `deciders` (the decision); `mail`, run in the `worker-housekeeping` program

**On failure:** A rename of an already moved file is a no-op. A target outside the mail root or inside the archive is refused. A refused snapshot, or facts that cannot be read, archives nothing.
