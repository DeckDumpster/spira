### `mail.tidy` (c)

**Trigger:** Cadence `SPIRA_RUNTIME_MAIL_TIDY_SECS`; early wake on `planning/`

**Reads:** The operator mailbox against the state of each message's ask

**Writes or publishes:** Moves settled messages into the mailbox's archive

**Library:** `mail`

**On failure:** A rename of an already moved file is a no-op. A target outside the archive directory is refused.
