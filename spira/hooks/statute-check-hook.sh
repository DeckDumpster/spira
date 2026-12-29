#!/usr/bin/env bash
# statute-check-hook.sh — PreToolUse hook (Bash) for the Concierge and persona sessions: a decision
# command governed by a statute not yet shown is refused with its text; the retry passes. With
# --compacted it is the PostCompact hook, and with --stop the Stop hook. The logic is
# `statute-check hook`; this hands over.
# INPUT: a PreToolUse payload on stdin, or with --call a call-started line.
# Override: STATUTE_CHECK_CONSIDERED="<slugs read, and why this complies>", logged.
set -uo pipefail
here="$(cd "$(dirname "$0")" && pwd -P)"
find_bin() {
    bin="$(command -v statute-check 2>/dev/null || true)"
    [ -n "$bin" ] || for d in "$here/../../bin" "$here/../.." ; do [ -x "$d/statute-check" ] && bin="$d/statute-check" && break; done
    [ -n "$bin" ]
}
# No fence: a Stop hook that refuses holds the session open, so this one only ever reports.
if [ "${1:-}" = --stop ]; then
    # A session opened by hand names no harness; this script's own place does.
    export SPIRA_RELEASE="${SPIRA_RELEASE:-${here%/spira/hooks}}"
    find_bin && timeout -k 1 25 "$bin" hook "$@" ||
        printf '{"systemMessage":"statute-check: this reply was not checked for a decision put to him"}\n'
    exit 0
fi
. "$here/fence-guard.sh" || { echo "statute-check-hook: its guard cannot be read; refused" >&2; exit 2; }

if [ "${1:-}" != --judge ]; then
    fence_guard statute-check-hook 25 "$0" "$@"
fi
shift
FENCE_NAME=statute-check-hook
find_bin || fence_refuse "no statute-check binary in the release, so no decision is checked"
"$bin" hook "$@" || fence_refuse "statute-check could not judge the call"
fence_allow
