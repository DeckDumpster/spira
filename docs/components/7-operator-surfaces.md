## 4.7 Operator surfaces

Signals reach the Concierge as broker topics, published by the component that owns the fact (the
watch, ask, mail and alarm families among them) and read through one `spira-sub follow` stream. No
file or pane carries them.

| Component | Binaries / units | Purpose, reads and writes |
|---|---|---|
| **mail** | `mail send\|template\|list\|read\|count\|unread-age\|done\|sendmail\|reconcile\|tidy\|ensure\|sweep-dismissed`; tasks `mail.reconcile` (1 min), `mail.tidy` (15 min) | The operator/persona channel as a Maildir tree `$SPIRA_MAIL/<mailbox>/{tmp,new,cur}`. One gate enforces lint, a repeat-suppression window and per-kind skeletons (`alert decision event note question report suit`). `reconcile` applies replies (matched by `In-Reply-To`, once per Message-ID) to the bead they answer: notes the answer, closes the ask, lifts the ask hold. |
| **mail delivery** | the `mail.arrived` source and the `mail.wake` task in `spira-runtime serve` | One file watch per registered mailbox (`SPIRA_MAIL_READERS`); after `SPIRA_MAIL_SETTLE` runs the reader's wake command, and keeps waking on `SPIRA_MAIL_WAKE_BACKOFF` while unread mail remains. A world stop holds the wake. |
| **spira-submission** | `spira-submission serve\|provision\|health`; the `submission` source of `spira-runtime serve` (the SMTP listener), task `submission-provision` | Authenticated implicit-TLS SMTP on a private-network address; hands each accepted message to `mail sendmail`, so a reply from any mail client behaves like a cockpit reply. |
| **asks** | `cockpit/moot-sweep.sh`, `cockpit/verify-asks.sh`; tasks `asks.moot`, `asks.verify` (15 min) | An ask carries `SPIRA_ASK_LABEL`. The Concierge hears of asks on `ask/#`; moot-sweep closes asks whose `MOOT-WHEN:` predicate passes; verify-asks closes asks whose `VERIFY:` command passes. |
| **panel** | `panel [--once]` | The decisions TUI (bottom-left cockpit pane): decisions, FYI, notifications and alerts read from the bead store by label. |
| **concierge** | `concierge.sh start\|here\|attach\|brief\|status\|wake\|stop`; `concierge.ensure` task (600 s) | The operator's session: a `claude` session on its own tmux socket composed from the `concierge` persona plus the statute book. |
