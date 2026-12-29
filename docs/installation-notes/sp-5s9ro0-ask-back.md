# Asking back on a question

- Mail has a new directory, `<mail>/thread/`, holding a copy of every reply on a question. Nothing
  deletes from it.
- A new `X-Spira-Kind`, `ask-back`, and a new header, `X-Spira-Answers: no`. The `mail`, `loom`,
  `lc-view` and worker programs must be from the same release: an older `mail.answers` would take an
  ask-back for an answer and close the question.
- Replies delivered before the upgrade are not copied; a question's page still reads them from the
  mailboxes that hold them.
