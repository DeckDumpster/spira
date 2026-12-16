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
cmd = sys.stdin.read()
ack = re.fullmatch(r"\s*work ack (am-[0-9a-f]+) (--accept|--decline (\"[^\"`$\\]+\"|\x27[^\x27]+\x27|[^\s;&|`$()<>\"\x27]+))\s*", cmd)
if ack and any(r["id"] == ack.group(1) for r in pending):
    sys.exit(0)
print("\n\n---\n\n".join(
    "Amendment %s from %s must be answered before you do anything else.\n\n%s\n\nRun `work ack %s --accept` to take it on, or `work ack %s --decline \"<why>\"`. Unanswered by its deadline, or declined, the amender may slay this session and requeue the bead with the amendment merged in."
    % (r["id"], r.get("amender", "the amender"), r.get("text", "").strip(), r["id"], r["id"])
    for r in pending))
' "$MAIL" "$BID")"
[ -n "$reason" ] || fence_allow
fence_block "$reason"
