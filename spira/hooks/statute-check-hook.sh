#!/usr/bin/env bash
# statute-check-hook.sh — PreToolUse hook (Bash) for the Concierge and persona sessions: the first
# decision command of each verb class in a window is refused with the governing statutes in full;
# the retry passes. The logic is `statute-check hook`; this finds the binary and hands over.
# INPUT: a PreToolUse payload on stdin, or with --call a call-started line.
# Override: STATUTE_CHECK_CONSIDERED="<slugs read, and why this complies>", logged.
set -uo pipefail
here="$(cd "$(dirname "$0")" && pwd -P)"
. "$here/fence-guard.sh" || { echo "statute-check-hook: its guard cannot be read; refused" >&2; exit 2; }

if [ "${1:-}" != --judge ]; then
    fence_guard statute-check-hook 25 "$0" "$@"
fi
shift
FENCE_NAME=statute-check-hook
bin="$(command -v statute-check 2>/dev/null || true)"
[ -n "$bin" ] || for d in "$here/../../bin" "$here/../.." ; do [ -x "$d/statute-check" ] && bin="$d/statute-check" && break; done
[ -n "$bin" ] || fence_refuse "no statute-check binary in the release, so no decision is checked"
"$bin" hook "$@" || fence_refuse "statute-check could not judge the call"
fence_allow
