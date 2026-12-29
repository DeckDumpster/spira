# Decisions put to the operator in chat are counted

The Concierge's session now runs `statute-check-hook.sh --stop` after each reply. The questions panel shows
the week's count; records are under `<run>/statute-check/chat-decisions/`.

To count other sessions opened in the wiki repository, add a `Stop` hook to that repository's
`.claude/settings.json` whose command is `<release in force>/spira/hooks/statute-check-hook.sh --stop`. A session
that does not already carry `SPIRA_TOML` needs it set in that command; without it the hook says the reply was not
checked. A
reply is counted once even if both hooks run, and a dwarf's is never counted.
