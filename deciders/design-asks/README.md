# design-asks

Holds a condition on `watch/design-asks/all` for each design page in `draft` or `in-review` that
no open ask names, with the writer its frontmatter gives (`unknown` when it gives none). A page
counts as named when its path, its slug or an artifact URL it carries appears in an open ask's
JSON or in a mail of a held ask (a mail carrying `X-Spira-Work-Bead: <id>`). A page that gains an
ask, or is approved, ends its condition.

When the pages cannot be listed, or the ask store cannot be read, it holds `DESIGN-ASKS FAILED`
instead and ends no page's condition. When the ask store's read is refused while a release
activation restarts the store, it changes nothing and looks again when the restart is over.

It is woken by a change under `planning/` or `lifecycle/`, in the wiki's design directories and
in every mailbox, and at most every `SPIRA_RUNTIME_DESIGN_ASKS_SECS` seconds. The open asks and
the held asks are store reads; the pages, the pages the mail names and the end of the restart are
what `worker-host` answers to `design-asks.observe`.
