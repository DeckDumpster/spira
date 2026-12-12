### `mail.answers` (b)

**Trigger:** No period. `mail.arrived` and a change under `SPIRA_MAIL`

**Reads:** Replies in the reply window that are not yet marked complete, and unread mail

**Writes or publishes:** Notes the reply on the original and work beads, closes the ask, lifts the hold, records the answer, writes a refused or abandoned line to the Concierge maildir, appends its ledger, publishes mailbox state to the broker; an event on `watch/mail.answers/event` per refused step

**Library:** the decider in `deciders/mail-answers`; `mail`, `bead` for the runners

**On failure:** Every store act marks its step on success and `fail:<step>` on failure, so a re-offered effect is a no-op. A typed store refusal is reported, not retried. A broker out of reach is logged and the values go out on reconnect.
