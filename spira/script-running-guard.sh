#!/usr/bin/env bash
# script-running-guard.sh — PreToolUse hook: refuse an in-place write to a shell script
# that a live process is executing. bash reads a script as it runs, so rewriting the same
# inode shifts the text under it. The exit is a sibling temp file and mv over the path.
#
# Override: SCRIPT_RUNNING_EDIT_CONSIDERED=1 (in the hook's environment).
# INPUT: a PreToolUse payload on stdin, or with --call a call-started line.
# Exit 2 BLOCKS the tool call and feeds stderr back to the model. Exit 0 allows.
set -uo pipefail
here="$(cd "$(dirname "$0")" && pwd -P)"
. "$here/hooks/fence-guard.sh" || { echo "script-running-guard: its guard cannot be read; refused" >&2; exit 2; }

if [ "${1:-}" != --judge ]; then
    [ -z "${SCRIPT_RUNNING_EDIT_CONSIDERED:-}" ] || exit 0
    fence_guard script-running-guard 25 "$0" "$@"
fi
shift
fence_read script-running-guard "$here/../bin" "${1:-}"

scripts="$(printf '%s' "$CALL_COMMAND" |
    GUARD_KIND="$CALL_KIND" GUARD_PATHS="$CALL_PATHS" GUARD_CWD="$CALL_CWD" python3 -c '
import os, re, shlex, sys

kind = os.environ["GUARD_KIND"]
cmd = sys.stdin.read()
cwd = os.environ["GUARD_CWD"] or os.getcwd()

def resolve(p, base=cwd):
    return os.path.realpath(os.path.join(base, os.path.expanduser(p)))

cands = []
if kind in ("edit", "delete", "move"):
    cands.extend(resolve(p) for p in os.environ["GUARD_PATHS"].split("\n") if p)
if cmd:
    toks = []
    try:
        toks = shlex.split(cmd, posix=True)
    except ValueError:
        toks = cmd.split()
    shpath = lambda t: t.endswith(".sh")
    for i, t in enumerate(toks):
        m = re.match(r"^\d*>>?\|?(.*)$", t)
        if m and not t.startswith(">&"):
            tgt = m.group(1) or (toks[i + 1] if i + 1 < len(toks) else "")
            if shpath(tgt):
                cands.append(resolve(tgt))
    for m in re.finditer(r"(?:^|[\s;&|(])\d*>>?\|?\s*[\"\x27]?([^\s\"\x27;&|)<>]+\.sh)(?=$|[\s\"\x27;&|)])", cmd):
        cands.append(resolve(m.group(1)))
    verbs = {"tee", "cp", "dd", "truncate", "sed", "perl", "install"}
    for i, t in enumerate(toks):
        if os.path.basename(t) in verbs:
            rest = toks[i + 1:]
            end = len(rest)
            for j, r in enumerate(rest):
                if r in ("&&", "||", ";", "|"):
                    end = j
                    break
            seg = rest[:end]
            if os.path.basename(t) == "sed" and not any(re.match(r"^-[a-zA-Z]*i", a) or a.startswith("--in-place") for a in seg):
                continue
            if os.path.basename(t) == "perl" and not any(re.match(r"^-[a-zA-Z]*i", a) for a in seg):
                continue
            if os.path.basename(t) in ("cp", "install"):
                seg = seg[-1:]
            for a in seg:
                a = a[3:] if a.startswith("of=") else a
                if shpath(a):
                    cands.append(resolve(a))
    if re.search(r"open\(", cmd) and re.search(r"[\"\x27](?:w|a|r\+|wb|ab|w\+|a\+)[\"\x27]", cmd):
        for m in re.finditer(r"[\"\x27]([^\"\x27\s]+\.sh)[\"\x27]", cmd):
            cands.append(resolve(m.group(1)))
        for m in re.finditer(r"(?:^|[\s=(])([^\s\"\x27()=]+\.sh)(?=$|[\s\"\x27;&|)])", cmd):
            cands.append(resolve(m.group(1)))

cands = [c for c in dict.fromkeys(cands) if os.path.isfile(c)]
if not cands:
    sys.exit(0)

print("\n".join(cands))
')" || fence_refuse "the scripts it writes cannot be read"
[ -n "$scripts" ] || fence_allow
held="$("$here/../bin/dwarf" script-holders <<<"$scripts")" ||
    fence_refuse "which scripts are running cannot be read"
[ -n "$held" ] || fence_allow
while IFS=$'\t' read -r pids script; do
    printf 'script-running-guard: BLOCKED %s: %s is being executed by live process(es) %s. A shell reads its script as it runs, so an in-place write shifts the text under it. Write a sibling temp file and mv it over the path (atomic replace; the running shell keeps the old inode), or set SCRIPT_RUNNING_EDIT_CONSIDERED=1.\n' \
        "$CALL_NAME" "$script" "$pids" >&2
done <<<"$held"
exit 2
