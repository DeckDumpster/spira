# Asking back on a question

- Mail has a new mailbox directory, `<mail>/thread/`, holding a copy of every reply on a question.
- Two new values of `X-Spira-Kind`: `ask-back` and `said`. Neither is applied to the store, so the
  `mail`, `loom`, `lc-view` and worker programs must be from the same release: an older `mail.answers`
  would take an ask-back for an answer and close the question.
- Replies delivered before the upgrade are not copied; a question's page still reads them from the
  mailboxes that hold them.
