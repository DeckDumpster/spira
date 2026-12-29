#!/usr/bin/env bash
# dwarf-fence.sh — PreToolUse hook: refuse queue-operating commands in dwarf sessions.
#
# Registered by dwarf.sh via --settings so it is bound to the dwarf, not to a global
# profile (law-guard-binds-the-caller). Only fires when SPIRA_DWARF is set.
#
# OVERRIDE (operator incidents only): the operator sets SPIRA_DWARF_OVERRIDE=1 before
# starting the session; a dwarf cannot set it from inside a running session.
#
# INPUT: a PreToolUse payload on stdin, or with --call a call-started line.
# EXIT: 0 allows, and blocks by printing {"decision":"block","reason":"..."}; 2 refuses a call
# it cannot judge.
set -uo pipefail
here="$(cd "$(dirname "$0")" && pwd -P)"
. "$here/fence-guard.sh" || { echo "dwarf-fence: its guard cannot be read; refused" >&2; exit 2; }

if [ "${1:-}" != --judge ]; then
    [ -n "${SPIRA_DWARF:-}" ] || exit 0
    [ -z "${SPIRA_DWARF_OVERRIDE:-}" ] || {
        printf 'dwarf-fence: SPIRA_DWARF_OVERRIDE set — bypassing fence (dwarf=%s)\n' "$SPIRA_DWARF" >&2
        exit 0
    }
    fence_guard dwarf-fence 25 "$0" "$@"
fi
shift
fence_read dwarf-fence "$here/../../bin" "${1:-}"

payload="$CALL_INPUT
$CALL_COMMAND
$CALL_PATHS"

# The database admin credential is the release/activation path's alone; a dwarf that can
# read it can act as database root over the store (any tool, any shape that names the file).
case "$payload" in
    *spira-lc-admin.credential*)
        printf 'dwarf-fence: BLOCKED dwarf=%s bead=%s: dwarves may not touch the database admin credential\n' "${SPIRA_DWARF:-?}" "${BEAD_ID:-?}" >&2
        printf '{"decision":"block","reason":"dwarves may not touch the database admin credential (spira-lc-admin.credential belongs to the release/activation path)"}\n'
        exit 11 ;;
esac

# bd's own credentials file carries the beads database user's password.
case "$payload" in
    *beads/credentials*|*BEADS_CREDENTIALS_FILE*)
        printf 'dwarf-fence: BLOCKED dwarf=%s bead=%s: dwarves may not touch the beads credentials file\n' "${SPIRA_DWARF:-?}" "${BEAD_ID:-?}" >&2
        printf '{"decision":"block","reason":"dwarves may not touch the beads database credentials (beads/credentials belongs to bd and the install path)"}\n'
        exit 11 ;;
esac

# A dwarf works only in its bead's worktree: the client would put an isolated subagent's tree
# in the harness checkout, outside the sanctioned root, with no lease and no holder record.
worktree_reason=""
case "$CALL_NAME" in
    EnterWorktree)
        worktree_reason="EnterWorktree is refused: a dwarf works only in its bead's own worktree" ;;
    Agent|Task)
        [ "$CALL_ISOLATION" != "worktree" ] || worktree_reason="isolation worktree is refused: a dwarf works only in its bead's own worktree" ;;
esac
if [ -n "$worktree_reason" ]; then
    worktree_reason="$worktree_reason. Run the subagent without isolation, in the bead's own worktree, or split independent deliverables with work split"
    printf 'dwarf-fence: BLOCKED bead=%s: %s\n' "${BEAD_ID:-?}" "$worktree_reason" >&2
    printf '{"decision":"block","reason":"%s"}\n' \
        "$(printf '%s' "$worktree_reason" | sed 's/"/\\"/g')"
    exit 11
fi

# A change to a file carries no shell command to parse, but it can still land bytes in
# $SPIRA_PROD the same as a redirect.
case "$CALL_KIND" in
    edit|delete|move)
        _config_dir="${XDG_CONFIG_HOME:-$HOME/.config}/spira"
        tw_reason=""
        while IFS= read -r file_path; do
            if [ -n "${SPIRA_PROD:-}" ]; then
                case "$file_path" in
                    "${SPIRA_PROD}"|"${SPIRA_PROD}"/*)
                        tw_reason="dwarves may not write to the production checkout \$SPIRA_PROD via $CALL_NAME (sp-kz8ob: use SPIRA_DWARF_OVERRIDE=1 for incidents)" ;;
                esac
            fi
            # The operator's own config is not this dwarf's ref either (law-an-dwarf-touches-only-its-own-ref).
            case "$file_path" in
                "${_config_dir}"|"${_config_dir}"/*)
                    tw_reason="dwarves may not write to the operator's config \$HOME/.config/spira via $CALL_NAME (sp-iks0y: a config change belongs in the bead's notes as a deploy step; use SPIRA_DWARF_OVERRIDE=1 for incidents)" ;;
            esac
        done <<<"$CALL_PATHS"
        if [ -n "$tw_reason" ]; then
            printf 'dwarf-fence: BLOCKED dwarf=%s bead=%s: %s\n' \
                "${SPIRA_DWARF:-?}" "${BEAD_ID:-?}" "$tw_reason" >&2
            fence_block "$tw_reason"
        fi ;;
esac

cmd="$CALL_COMMAND"
[ -n "$cmd" ] || fence_allow

# STRUCTURAL, NOT CHARGED-AFTER-THE-FACT (sp-4o925). A headless session has no notification
# channel: backgrounding a command and ending the turn to "wait for" it orphans the process
# when the session exits, and dwarf.sh's yield-headless disposition only charges an attempt
# for a mistake already made. Refusing the parameter removes the mechanism instead.
rib="$CALL_BACKGROUND"
if [ "$rib" = "1" ]; then
    reason="dwarf sessions run headless and cannot be woken by a background task notification (sp-4o925: run_in_background is refused) — run this command in the foreground instead"
    printf 'dwarf-fence: BLOCKED dwarf=%s bead=%s: %s\n' \
        "${SPIRA_DWARF:-?}" "${BEAD_ID:-?}" "$reason" >&2
    printf '{"decision":"block","reason":"%s"}\n' \
        "$(printf '%s' "$reason" | sed 's/"/\\"/g')"
    exit 11
fi

# Returns "1" if $1 is executed in $2 — by bare name (the release's tools are invoked by
# name on PATH, sp-gypjk) or by a path ending /$1, directly or through bash/sh/source; ""
# if it only appears as an argument (a git file operation, a cat). Splits compound commands
# on shell separators and newlines; a heredoc body is inert unless a shell reads it. An optional $3 names the verbs that stay allowed, comma-separated, each one word or more (stats,round status).
# An optional $4 (comma-separated) inverts that to a deny-list: only a subcommand named in
# it counts as a hit, so e.g. "release build"/"release status" pass while "release
# activate" does not (used for the release crate's own mutating subcommands, sp-jsnbm).
_exec_ctx() {
    printf '%s' "$2" | fence_py -c '
import sys, re
script = sys.argv[1]; cmd = sys.stdin.read()
allow = sys.argv[2] if len(sys.argv) > 2 else ""
deny = sys.argv[3].split(",") if len(sys.argv) > 3 and sys.argv[3] else None
EXEC = {"bash", "sh", "ksh", "zsh", "dash", "source", ".", "exec", "env", "timeout"}
def is_script(tok):
    return tok == script or tok.endswith("/" + script)
HEREDOC = re.compile(r"<<-?\s*[\"\x27]?([A-Za-z_][A-Za-z_0-9]*)")
def strip_heredocs(text):
    out = []; end = None; keep = False
    for line in text.split("\n"):
        if end is not None:
            if line.strip() == end: end = None
            elif keep: out.append(line)
            continue
        out.append(line)
        m = HEREDOC.search(line)
        if m:
            end = m.group(1)
            keep = re.search(r"\b(bash|sh|zsh|dash|ksh)\b", line[:m.start()]) is not None
    return "\n".join(out)
def hit(text, depth=0):
    for sub in re.split(r"&&|\|\||;|\||\n", strip_heredocs(text)):
        toks = sub.replace("\"", " ").replace("'"'"'", " ").split()
        while toks and "=" in toks[0] and not toks[0].startswith("="):
            toks = toks[1:]
        while toks and toks[0] in EXEC:
            toks = toks[1:]
            if toks and toks[0] == "-c" and depth < 3:
                if hit(" ".join(toks[1:]), depth + 1): return True
                toks = []
                break
            while toks and (toks[0].startswith("-") or toks[0].isdigit() or "=" in toks[0]):
                toks = toks[1:]
        if toks and is_script(toks[0]):
            if any(toks[1:1 + len(a.split())] == a.split() for a in allow.split(",") if a):
                continue
            if deny is not None:
                if len(toks) > 1 and toks[1] in deny:
                    return True
                continue
            return True
    return False
if hit(cmd): print("1")
' "$1" "${@:3}"
}

reason=""

for _script in landing.sh deploy.sh; do
    case "$cmd" in
        *"$_script"*)
            [ "$(_exec_ctx "$_script" "$cmd")" = "1" ] && { reason="dwarves may not call $_script (sp-kz8ob: landing and batch handle forge writes; use SPIRA_DWARF_OVERRIDE=1 for incidents)"; break; } ;;
    esac
done

# The incoming hold is the operator's and the Concierge's switch, under `world`'s own name and
# the store verb behind it.
if [ -z "$reason" ]; then
    case "$cmd" in
        *incoming*)
            { [ "$(_exec_ctx world "$cmd" "" "hold-incoming,release-incoming")" = "1" ] ||
                [ "$(_exec_ctx spira-lc "$cmd" "" "incoming-hold")" = "1" ]; } &&
                reason="dwarves may not set or lift the incoming hold (law-dwarves-never-operate-the-queue): ask the Concierge with work blocked --to concierge; use SPIRA_DWARF_OVERRIDE=1 for incidents" ;;
    esac
fi

# Answering a question is the operator's alone. Loom believes the login header from anything on
# this machine, so a command that sends it, or names the answer route's URL, is refused.
if [ -z "$reason" ]; then
    _sends_login="tailscale-user-login[\"']?[[:space:]]*:"
    _answer_url="(https?://|:[0-9]+)[^[:space:]\"']*/beads/[^/[:space:]\"']+/answer"
    if [[ "${cmd,,}" =~ $_sends_login || "${cmd,,}" =~ $_answer_url ]]; then
        reason="dwarves may not answer the operator's questions in Loom: only the operator answers; ask with work ask"
    fi
fi

# release's mutating subcommands (activate, install-tarball, rollback — sp-jsnbm: the
# release crate's DESIGN.md) replace activate.sh's own fence entry: deploy.sh and
# land-local are the only callers. build/verify/prune/status/stage/canary stay allowed —
# a dwarf may legitimately run those against its own worktree.
if [ -z "$reason" ]; then
    case "$cmd" in
        *release*)
            [ "$(_exec_ctx release "$cmd" "" "activate,install-tarball,rollback")" = "1" ] && \
                reason="dwarves may not call release activate/install-tarball/rollback (sp-kz8ob: landing and batch handle forge writes; use SPIRA_DWARF_OVERRIDE=1 for incidents)" ;;
    esac
fi

if [ -z "$reason" ]; then
    # queue.sh is the queue binary now (queue/DESIGN.md §7.2 row 18), invoked by name:
    # match either, bare or by path; `stats` and `round status` are the read-only verbs.
    case "$cmd" in
        *queue*)
            { [ "$(_exec_ctx "queue.sh" "$cmd" "stats,round status")" = "1" ] || [ "$(_exec_ctx "queue" "$cmd" "stats,round status")" = "1" ]; } && \
                reason="dwarves may not operate the queue (sp-kz8ob: queue stats and queue round status are the read-only subcommands; use SPIRA_DWARF_OVERRIDE=1 for incidents)" ;;
    esac
fi

if [ -z "$reason" ]; then
    case "$cmd" in
        *"gh pr create"*|*"gh pr edit"*|*"gh pr merge"*|*"gh pr close"*|\
        *"gh release create"*|*"gh release edit"*|*"gh release delete"*|\
        *"gh workflow run"*|\
        *"gh run rerun"*|*"gh run cancel"*)
            reason="dwarves carry no forge credentials (sp-kz8ob: forge writes go through landing.sh and the batcher)" ;;
    esac
fi

if [ -z "$reason" ]; then
    case "$cmd" in
        *"git push"*|*"git -C"*" push "*)
            reason="dwarves carry no push credentials (sp-kz8ob: landing.sh and the batcher handle all merges and pushes)" ;;
    esac
fi

if [ -z "$reason" ] && [ -n "${SPIRA_RUN:-}" ]; then
    # Refuse write shapes only, mirroring the \$SPIRA_PROD rule below: reads, script
    # execution and mentions of the path in prose (a heredoc body, a quoted string) are
    # permitted (sp-ozym9; law-a-matcher-reads-code-not-prose). The retired landing
    # ledger is no longer fenced: the lifecycle cutover deleted it (sp-2c1n0, sp-j7l3q).
    case "$cmd" in
        *">${SPIRA_RUN}/queue"*|*"> ${SPIRA_RUN}/queue"*|\
        *">>${SPIRA_RUN}/queue"*|*">> ${SPIRA_RUN}/queue"*)
            reason="dwarves may not write to \$SPIRA_RUN/queue (sp-kz8ob: use SPIRA_DWARF_OVERRIDE=1 for incidents)" ;;
    esac
    if [ -z "$reason" ]; then
        _run_write="$(printf '%s' "$cmd" | fence_py -c '
import sys, re
cmd = sys.stdin.read()
guarded = sys.argv[1:]
WRITE = {"rm", "mv", "cp", "truncate", "tee", "install", "ln", "chmod", "chown", "mkdir"}
for seg in re.split(r"&&|\|\||;|\||\n", cmd):
    seg = seg.strip()
    if not seg or not any(g in seg for g in guarded):
        continue
    rem = seg
    while True:
        m = re.match(r"^[A-Za-z_][A-Za-z0-9_]*=[^\s]*\s+", rem)
        if not m:
            break
        rem = rem[m.end():]
    toks = rem.split()
    if not toks:
        continue
    t0 = toks[0].split("/")[-1]
    if t0 in WRITE:
        print("1"); sys.exit(0)
    if t0 == "sed":
        for t in toks[1:]:
            if t == "-i" or (t.startswith("-") and not t.startswith("--") and "i" in t[1:]):
                print("1"); sys.exit(0)
' "${SPIRA_RUN}/queue")"
        [ "$_run_write" = "1" ] && reason="dwarves may not write to \$SPIRA_RUN/queue (sp-kz8ob: use SPIRA_DWARF_OVERRIDE=1 for incidents)"
    fi
fi

# The operator's config lives outside every worktree, so it is never this dwarf's ref to
# write (law-an-dwarf-touches-only-its-own-ref): sp-iks0y, an Edit tool call landed an
# unlanded clause in the operator's live repo-map and broke the in-force gate.
if [ -z "$reason" ]; then
    _config_dir="${XDG_CONFIG_HOME:-$HOME/.config}/spira"
    case "$cmd" in
        *">${_config_dir}"*|*"> ${_config_dir}"*|\
        *">>${_config_dir}"*|*">> ${_config_dir}"*)
            reason="dwarves may not write to the operator's config \$HOME/.config/spira (sp-iks0y: a config change belongs in the bead's notes as a deploy step; use SPIRA_DWARF_OVERRIDE=1 for incidents)" ;;
    esac
    if [ -z "$reason" ]; then
        _config_write="$(printf '%s' "$cmd" | fence_py -c '
import sys, re
cmd = sys.stdin.read()
guarded = sys.argv[1]
WRITE = {"rm", "mv", "cp", "truncate", "tee", "install", "ln", "chmod", "chown", "mkdir"}
for seg in re.split(r"&&|\|\||;|\||\n", cmd):
    seg = seg.strip()
    if not seg or guarded not in seg:
        continue
    rem = seg
    while True:
        m = re.match(r"^[A-Za-z_][A-Za-z0-9_]*=[^\s]*\s+", rem)
        if not m:
            break
        rem = rem[m.end():]
    toks = rem.split()
    if not toks:
        continue
    t0 = toks[0].split("/")[-1]
    if t0 in WRITE:
        print("1"); sys.exit(0)
    if t0 == "sed":
        for t in toks[1:]:
            if t == "-i" or (t.startswith("-") and not t.startswith("--") and "i" in t[1:]):
                print("1"); sys.exit(0)
' "$_config_dir")"
        [ "$_config_write" = "1" ] && reason="dwarves may not write to the operator's config \$HOME/.config/spira (sp-iks0y: a config change belongs in the bead's notes as a deploy step; use SPIRA_DWARF_OVERRIDE=1 for incidents)"
    fi
fi

if [ -z "$reason" ] && [ -n "${SPIRA_PROD:-}" ]; then
    # Refuse write shapes only; reads and script execution from prod are permitted.
    # Redirect syntax is matched positionally. Command names are checked only as the
    # first word of each pipeline segment so prose containing "rm " embedded in other
    # words (e.g. "arm in") cannot trip the guard (law-a-matcher-reads-code-not-prose).
    case "$cmd" in
        *">${SPIRA_PROD}"*|*"> ${SPIRA_PROD}"*|\
        *">>${SPIRA_PROD}"*|*">> ${SPIRA_PROD}"*)
            reason="dwarves may not write to the production checkout \$SPIRA_PROD (sp-kz8ob: use SPIRA_DWARF_OVERRIDE=1 for incidents)" ;;
    esac
    if [ -z "$reason" ]; then
        _prod_write="$(printf '%s' "$cmd" | fence_py -c '
import sys, re
cmd = sys.stdin.read()
prod = sys.argv[1]
GIT_WRITE = {"commit", "reset", "checkout", "clean", "add"}
WRITE = {"rm", "mv", "tee"}
for seg in re.split(r"&&|\|\||;|\||\n", cmd):
    seg = seg.strip()
    if not seg or prod not in seg:
        continue
    rem = seg
    while True:
        m = re.match(r"^[A-Za-z_][A-Za-z0-9_]*=[^\s]*\s+", rem)
        if not m:
            break
        rem = rem[m.end():]
    toks = rem.split()
    if not toks:
        continue
    t0 = toks[0].split("/")[-1]
    if t0 in WRITE:
        print("1"); sys.exit(0)
    if t0 == "sed":
        for t in toks[1:]:
            if t == "-i" or (t.startswith("-") and not t.startswith("--") and "i" in t[1:]):
                print("1"); sys.exit(0)
        continue
    if t0 == "git":
        i = 1
        while i < len(toks):
            if toks[i] == "-C" and i + 1 < len(toks) and prod in toks[i+1]:
                if any(s in GIT_WRITE for s in toks[i+2:]):
                    print("1"); sys.exit(0)
                break
            i += 1
' "${SPIRA_PROD}")"
        [ "$_prod_write" = "1" ] && reason="dwarves may not write to the production checkout \$SPIRA_PROD (sp-kz8ob: use SPIRA_DWARF_OVERRIDE=1 for incidents)"
    fi
fi

# A tool list matches a command's text; git bundles short flags and jq reads `env` inside its
# program, so these two are judged on the words.
if [ -z "$reason" ]; then
    case "$cmd" in
        *grep*|*jq*)
            _leak="$(printf '%s' "$cmd" | fence_py -c '
import re, shlex, sys
try:
    lex = shlex.shlex(sys.stdin.read(), posix=True, punctuation_chars=True)
    lex.whitespace_split = True
    toks = list(lex)
except ValueError:
    sys.exit(0)
segs = [[]]
for t in toks:
    if t and set(t) <= set("&|;()<>"):
        segs.append([])
    else:
        segs[-1].append(t)
def opens(args):
    skip = False
    for a in args:
        if skip:
            skip = False
        elif a == "--":
            return False
        elif a.startswith("--op"):
            return True
        elif a.startswith("-") and not a.startswith("--"):
            for i, c in enumerate(a[1:], 1):
                if c == "O":
                    return True
                if c in "efmABC":
                    skip = i == len(a) - 1
                    break
    return False
for seg in segs:
    while seg and (seg[0] in ("timeout", "env", "command", "nice") or seg[0][:1].isdigit() or "=" in seg[0]):
        seg = seg[1:]
    if not seg:
        continue
    name, args = seg[0].split("/")[-1], seg[1:]
    if name == "git":
        while args[:1] in (["-C"], ["-c"]):
            args = args[2:]
        if args[:1] == ["grep"] and opens(args[1:]):
            print("pager"); break
    if name == "jq" and any(re.search(r"\$ENV\b|(?<![.\w$/-])env(?![\w-])", a) for a in args):
        print("env"); break
' )"
            [ "$_leak" = "pager" ] && reason="git grep -O runs a program on the files it matches: search without it"
            [ "$_leak" = "env" ] &&
                reason="jq env and \$ENV print a process's environment into the transcript: pass the one value with --arg" ;;
    esac
fi

if [ -z "$reason" ]; then
    _pattern_kill="$(printf '%s' "$cmd" | fence_py -c '
import re, shlex, sys
PREFIX = {"sudo", "env", "timeout", "nohup", "nice", "command", "exec", "time"}
FINDERS = {"pgrep", "pidof", "pkill", "ps", "grep", "awk", "pidwait"}
def segments(text):
    try:
        lex = shlex.shlex(text, posix=True, punctuation_chars=True)
        lex.whitespace_split = True
        toks = list(lex)
    except ValueError:
        toks = text.split()
    segs, cur = [], []
    for t in toks:
        if t and set(t) <= set("&|;()"):
            segs.append((cur, t)); cur = []
        else:
            cur.append(t)
    segs.append((cur, ""))
    return segs
def head(toks):
    i = 0
    while i < len(toks):
        t = toks[i]
        if re.match(r"^[A-Za-z_][A-Za-z0-9_]*=", t) or t in PREFIX or t in ("do", "then", "{") or (i > 0 and (t.startswith("-") or t[:1].isdigit())):
            i += 1
            continue
        return toks[i].split("/")[-1], toks[i + 1:]
    return "", []
def hit(text, depth=0):
    if re.search(r"(^|[;&|(\s])kill\s[^;&]*(\$\(|`)[^)`]*\b(pgrep|pidof|ps|grep|awk)\b", text):
        return True
    pipeline = []
    for toks, sep in segments(text):
        name, rest = head(toks)
        words = {w.split("/")[-1] for w in toks}
        lead = [w for w in toks if not re.match(r"^[A-Za-z_][A-Za-z0-9_]*=", w)][:1]
        if lead and lead[0] in PREFIX and words & {"pkill", "killall", "pidwait"}:
            return True
        if name in ("pkill", "killall", "pidwait"):
            return True
        if name in ("kill", "xargs") and "kill" in words and any(h in FINDERS for h in pipeline):
            return True
        flag = [k for k, w in enumerate(rest) if re.match(r"^-[a-z]*c$", w)]
        if name in ("bash", "sh", "zsh", "dash", "ksh") and flag and depth < 3:
            j = flag[0]
            if j + 1 < len(rest) and hit(rest[j + 1], depth + 1):
                return True
        if name == "xargs" and any(r.split("/")[-1] in ("kill", "pkill") for r in rest):
            if any(h in FINDERS for h in pipeline):
                return True
        pipeline.append(name)
        if sep != "|" and not (sep == ";" and "while" in pipeline):
            pipeline = []
    return False
if hit(sys.stdin.read()): print("1")
' )"
    [ "$_pattern_kill" = "1" ] && \
        reason="dwarves may not kill by pattern (pkill, killall, pgrep|xargs kill match other sessions' processes, the Concierge's included; law-guard-binds-the-caller): kill by PID after reading /proc/<pid>/cmdline, or stop a systemd unit by name with systemctl --user stop <unit>; SPIRA_DWARF_OVERRIDE=1 for incidents"
fi

# Judged on the commands the shell would run, so a word inside a quoted argument is not one.
# A restricted PATH does not stop an absolute path. `dwarf search-fence` (search_fence.rs STORE_REFUSAL) is the override-proof twin of the bd rule.
if [ -z "$reason" ]; then
    _runs="$(printf '%s' "$cmd" | fence_py -c '
import re, shlex, sys
BD = {"bd", "bd-embedded", "bdq"}
PREFIX = {"sudo", "env", "timeout", "nohup", "nice", "command", "exec", "time", "xargs"}
ARGFLAGS = {"-u", "-g", "-U", "-C", "-n", "-s", "-k"}
ASSIGN = re.compile(r"^[A-Za-z_][A-Za-z0-9_]*=")
SHELLS = ("bash", "sh", "zsh", "dash", "ksh")
# The command reading a heredoc is a shell, so its body runs.
FEEDS_SHELL = re.compile(r"(^|[\s;&|(/])(%s)(\s+-\S+)*\s*$" % "|".join(SHELLS))
def strip_heredocs(text):
    out, end, keep = [], None, False
    for line in text.replace("\\\n", " ").split("\n"):
        if end is not None:
            if line.strip() == end:
                end = None
            elif keep:
                out.append(line)
            continue
        out.append(line)
        m = re.search(r"<<-?\s*[\"\x27]?([A-Za-z0-9_]+)[\"\x27]?", line)
        if m:
            end = m.group(1)
            keep = FEEDS_SHELL.search(line[:m.start()]) is not None
    return " ; ".join(out)
def segments(text):
    text = text.replace("`", " ; ").replace("$(", " ; ")
    try:
        lex = shlex.shlex(text, posix=True, punctuation_chars=True)
        lex.whitespace_split = True
        # The lines are already joined, so a comment would swallow every command after it.
        lex.commenters = ""
        toks = list(lex)
    except ValueError:
        toks = text.split()
    segs, cur = [], []
    for t in toks:
        if t and set(t) <= set("&|;()"):
            segs.append(cur); cur = []
        else:
            cur.append(t)
    segs.append(cur)
    return segs
# `world`, `world status` and its usage only read; a redirection is not an argument.
def reads_only(args):
    words, k = [], 0
    while k < len(args):
        w = args[k]
        if set(w) <= set("<>&"):
            k += 2
            continue
        if not (w.isdigit() and k + 1 < len(args) and args[k + 1][:1] in ("<", ">")):
            words.append(w)
        k += 1
    return not words or words[0] in ("status", "--help", "-h")
# The shell runs a substitution inside double quotes; the lexer reads it as part of one word.
def quoted_substitutions(text):
    found, quoted, i = [], False, 0
    while i < len(text):
        c = text[i]
        if c == "\\":
            i += 2
            continue
        if c == "\"":
            quoted = not quoted
        elif c == "\x27" and not quoted:
            end = text.find(c, i + 1)
            i = len(text) if end < 0 else end
        elif quoted and c == "`":
            end = text.find(c, i + 1)
            end = len(text) if end < 0 else end
            found.append(text[i + 1:end])
            i = end
        elif quoted and text.startswith("$(", i):
            level, j = 1, i + 2
            while j < len(text) and level:
                level += {"(": 1, ")": -1}.get(text[j], 0)
                j += 1
            found.append(text[i + 2:j - 1 if not level else j])
            i = j - 1
        i += 1
    return found
def hit(text, depth=0):
    if depth < 3:
        for inner in quoted_substitutions(text):
            found = hit(inner, depth + 1)
            if found:
                return found
    for toks in segments(text):
        i = 0
        while i < len(toks):
            t = toks[i]
            if t.startswith("BEADS_DIR=") or (t in ("export", "declare", "typeset", "local", "readonly") and any(w.startswith("BEADS_DIR") for w in toks[i + 1:])):
                return "store"
            if ASSIGN.match(t) or t in ("do", "then", "{", "!", "if", "while", "until", "else", "elif"):
                i += 1; continue
            if t.split("/")[-1] in PREFIX:
                i += 1
                while i < len(toks) and (toks[i].startswith("-") or toks[i][:1].isdigit() or ASSIGN.match(toks[i])):
                    if toks[i] in ARGFLAGS: i += 1
                    i += 1
                continue
            break
        if i >= len(toks):
            continue
        name, rest = toks[i].split("/")[-1], toks[i + 1:]
        if name in BD:
            return "store"
        if name == "slay" or (name == "world" and not reads_only(rest)):
            return name
        flag = [k for k, w in enumerate(rest) if re.match(r"^-[a-z]*c$", w)]
        if name in SHELLS and flag and depth < 3:
            j = flag[0]
            found = hit(strip_heredocs(rest[j + 1]), depth + 1) if j + 1 < len(rest) else ""
            if found:
                return found
        if name == "eval" and depth < 3:
            found = hit(" ".join(rest), depth + 1)
            if found:
                return found
        if name == "find" and depth < 3:
            for k, w in enumerate(rest):
                if w in ("-exec", "-execdir", "-ok", "-okdir"):
                    found = hit(shlex.join(rest[k + 1:]), depth + 1)
                    if found:
                        return found
    return ""
print(hit(strip_heredocs(sys.stdin.read())))
' )"
    case "$_runs" in
        store) reason="dwarves may not run bd/bdq directly (law-only-spira-lc-talks-to-the-stores): file with work file \"<title>\" --for builder --repo <name> --body-file -, note with work note-on <id> -, find with work search \"<q>\"; SPIRA_DWARF_OVERRIDE=1 for incidents" ;;
        slay|world) reason="dwarves may not call $_runs (law-dwarves-never-operate-the-queue): world status is the one read; ask the Concierge with work blocked --to concierge; SPIRA_DWARF_OVERRIDE=1 for incidents" ;;
    esac
fi

[ -n "$reason" ] || fence_allow

printf 'dwarf-fence: BLOCKED dwarf=%s bead=%s: %s\n' \
    "${SPIRA_DWARF:-?}" "${BEAD_ID:-?}" "$reason" >&2

printf '{"decision":"block","reason":"%s"}\n' \
    "$(printf '%s' "$reason" | sed 's/"/\\"/g')"
exit 11
