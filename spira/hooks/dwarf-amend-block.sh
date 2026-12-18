#!/usr/bin/env bash
# dwarf-amend-block.sh — PreToolUse hook: block every tool call while an amendment to this
# dwarf's bead is unanswered, except the `work ack` that answers it.
# INPUT: a PreToolUse payload on stdin, or with --call a call-started line.
set -uo pipefail
here="$(cd "$(dirname "$0")" && pwd -P)"
. "$here/fence-guard.sh" || { echo "dwarf-amend-block: its guard cannot be read; refused" >&2; exit 2; }
MAIL="${SPIRA_MAIL:-}"; BID="${BEAD_ID:-}"

if [ "${1:-}" != --judge ]; then
    [ -n "$MAIL" ] && [ -n "$BID" ] || exit 0
    fence_guard dwarf-amend-block 25 "$0" "$@"
fi
shift
fence_read dwarf-amend-block "$here/../../bin" "${1:-}"
[ -d "$MAIL/dwarf-$BID/amend" ] || fence_allow

command=""
[ "$CALL_KIND" != execute ] || command="$CALL_COMMAND"
reason="$(printf '%s' "$command" | fence_py -c '
import glob, json, os, re, sys
mail, bid = sys.argv[1], sys.argv[2]
pending = []
for f in sorted(glob.glob(os.path.join(mail, "dwarf-" + bid, "amend", "am-*.json"))):
    try:
        r = json.load(open(f))
    except Exception:
        continue
    if r.get("state") == "pending":
        pending.append(r)
if not pending:
    sys.exit(0)
def words(cmd):
    out, cur, i, started = [], "", 0, False
    while i < len(cmd):
        c = cmd[i]
        if c in " \t":
            if started:
                out.append(cur)
            cur, started, i = "", False, i + 1
        elif c == "\x27":
            j = cmd.find("\x27", i + 1)
            if j < 0:
                return None
            cur, started, i = cur + cmd[i + 1:j], True, j + 1
        elif c == "\x22":
            i += 1
            while i < len(cmd) and cmd[i] != "\x22":
                if cmd[i] in "$`":
                    return None
                if cmd[i] == "\\" and i + 1 < len(cmd) and cmd[i + 1] in "$`\x22\\":
                    i += 1
                cur, i = cur + cmd[i], i + 1
            if i >= len(cmd):
                return None
            started, i = True, i + 1
        elif c == "\\" and i + 1 < len(cmd) and cmd[i + 1] != "\n":
            cur, started, i = cur + cmd[i + 1], True, i + 2
        elif c in ";&|<>()$`\n\\#*?[]{}~!":
            return None
        else:
            cur, started, i = cur + c, True, i + 1
    if started:
        out.append(cur)
    return out

cmd = sys.stdin.read()
w = words(cmd.strip())
if w and w[:2] == ["work", "ack"] and w[3:4] in (["--accept"], ["--decline"]) and len(w) == (4 if w[3] == "--accept" else 5) and w[4:5] != [""] and any(r["id"] == w[2] for r in pending):
    sys.exit(0)
print("\n\n---\n\n".join(
    "Amendment %s from %s must be answered before you do anything else.\n\n%s\n\nRun `work ack %s --accept` to take it on, or `work ack %s --decline \"<why>\"`. Unanswered by its deadline, or declined, the amender may slay this session and requeue the bead with the amendment merged in."
    % (r["id"], r.get("amender", "the amender"), r.get("text", "").strip(), r["id"], r["id"])
    for r in pending))
' "$MAIL" "$BID")"
[ -n "$reason" ] || fence_allow
fence_block "$reason"
