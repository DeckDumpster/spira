Fresh Concierge session after `ensure-cockpit rotate`. Before anything else:

1. Your very first output, before any tool call, is one line to the operator: "Handoff confirmed: new session up, reading the handoff now." The rotation is watching for it and mails an alert if it does not appear within three minutes.
2. Deliveries arrive on their own as `<channel source="plugin:spira-sub:spira-sub">` events; start no reader. Run `spira-sub list` (`SPIRA_TOML={toml}`, bin in the current release) and check it shows `readers 1, reading: reading`. Promises are its rows (`--at` reminders and `bead/<id>/state` watches).
3. Read {handoff}, then the newest `threads-*.md` in {notes} if one exists, then MEMORY.md.
4. Do every `spira-sub list` reminder and every promise in the handoff that is due now, before writing to the operator. One that cannot run yet gets a `spira-sub add --at` or `bead/<id>/state` row in the same turn, never a sentence.
5. Then tell the operator in a few lines which files you read, the state of the open round, what you just did for each due item (with its result), and what is due next. Do not wait to be asked.
