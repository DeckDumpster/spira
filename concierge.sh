#!/usr/bin/env bash
# concierge.sh — the name the `concierge` program is called by: loads the configuration, then
# hands over to it. `concierge.sh help` lists the verbs.
here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd -P)"
case "${1:-}" in -h|--help|help) ;; *)
    . "$here/spira/conf.sh" || exit 1
    spira_require claude tmux || exit 1
    export SPIRA_COCKPIT SPIRA_DB SPIRA_HOME SPIRA_REPO SPIRA_RUN SPIRA_RUNES \
        SPIRA_STATUTE_CORE_LOCAL SPIRA_TOKEN_PROJECTS SPIRA_TOML SPIRA_WIKI ;;
esac
command -v concierge >/dev/null 2>&1 || {
    printf 'concierge: concierge is not on PATH (the launcher sets PATH to a release) — refusing.\n' >&2
    exit 75
}
exec -a "$0" concierge --root "$here" --home "${SPIRA_HOME:-}" --repo "${SPIRA_REPO:-}" "$@"
