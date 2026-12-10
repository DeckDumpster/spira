# inbox-mail

Asks the `source-watchers` program to run the mail check when what it saw of the reader mailboxes
moved since the last successful check, or a mailbox's unread age came due after it. A check that
failed is asked again at the next look; one that succeeded is carried, whatever it said, because
the check mails the operator itself.
