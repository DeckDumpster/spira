#!/usr/bin/env bash
# fence-guard.sh — Sourced, never executed. What each shell fence does so that no end of its
# judging but a verdict lets a call run.

# The fence as its hook command: judges in a child, and refuses unless the child says allow (10)
# or prints its own refusal (11). Claude Code runs a call whose hook dies or times out, so the
# deadline is under the hook's own and a signal refuses.
fence_guard() { # <name> <seconds> <fence script> [args…]
    local name="$1" seconds="$2" script="$3" rc
    shift 3
    trap 'kill "$!" 2>/dev/null; printf "%s: killed while judging the call; refused\n" "$name" >&2; exit 2' TERM INT HUP
    timeout -k 1 "$seconds" bash "$script" --judge "$@" <&0 &
    wait "$!"
    rc=$?
    case "$rc" in
        10 | 11) exit 0 ;;
        2) exit 2 ;;
    esac
    printf '%s: judging the call ended without a verdict (status %s); refused\n' "$name" "$rc" >&2
    exit 2
}

fence_allow() { exit 10; }

fence_refuse() { # <why>
    printf '%s: refused: %s\n' "${FENCE_NAME:-fence}" "$1" >&2
    exit 2
}

fence_block() { # <reason>
    printf '%s' "$1" | python3 -I -c '
import json, sys
print(json.dumps({"decision": "block", "reason": sys.stdin.read()}, separators=(",", ":")))' ||
        fence_refuse "$1"
    exit 11
}

# Reads the call on stdin into CALL_*: a PreToolUse payload, or with `--call` a call-started
# line. From here on a matcher run through fence_py that fails refuses the call.
fence_read() { # <name> <release bin dir> [--call]
    FENCE_NAME="$1"
    trap 'fence_refuse "a matcher could not run, so the call is not judged"' USR1
    local adapter="$2/saga-adapter" vars flag=--claude
    [ "${3:-}" != --call ] || flag=
    [ -x "$adapter" ] || adapter="$(command -v saga-adapter)" ||
        fence_refuse "no saga-adapter in the release, so the call cannot be read"
    # shellcheck disable=SC2086
    vars="$("$adapter" call $flag)" || fence_refuse "the call cannot be read"
    eval "$vars"
    [ -n "${CALL_KIND:-}" ] || fence_refuse "the call cannot be read"
}

fence_py() {
    python3 "$@" || {
        kill -s USR1 $$
        return 1
    }
}
