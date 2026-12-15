#!/usr/bin/env bash
#
# session.sh — the coding agent's SessionStart hook: what is watching, what is unread,
# unread mail, and — on the concierge socket only — the standing event subscriptions.
# Registered by `release session-hook install`.
#
# WHY A HOOK CAN ONLY PRINT. A command hook communicates with the client through stdout,
# stderr and an exit code only — it cannot call a tool. The OUTER HARNESS owns the watcher
# processes; systemd keeps them alive.
#
# IT PRINTS A SUMMARY, NEVER A REPLAY. Everything here lands in a context window that has
# just opened, which is the most expensive place text in this harness can go. One line per
# watcher — name, health, unit state, unread count — and nothing else; the session re-attaches
# with `watchd tail <name>`, which replays from its cursor anyway, so an event preview here
# would be paid twice.
#
# NO WATCHERS MEANS NO OUTPUT. This is registered in the client's own settings file, so it
# runs in every session on the box whatever repository that session is in. A harness with an
# empty manifest therefore prints nothing at all — a banner in every session for a thing the
# operator does not use is exactly the noise this replaced.
#
# IT ALWAYS EXITS 0. A SessionStart hook that exits non-zero is surfaced to the user as a
# hook error, and a watcher summary is never worth a broken session start.
#
# THIS DIRECTORY ALSO SERVES AS git's `core.hooksPath`, which is why this file has a suffix
# and the git hooks beside it do not: git resolves a hook by its exact name, so anything named
# after one — `pre-commit`, `pre-push` — becomes a git hook whatever it was written for. Give a
# client hook a `.sh` name and the two cannot collide.
set -uo pipefail

# `session.sh end` is the SessionEnd registration: it only spools the ended transcript's path
# for the runtime's sweep.archive, which stores it at its next start if the runtime is stopped
# and so was not watching (a running one hears the write itself, so a line lost to its log's rewrite costs nothing). Before the dwarf exit below: a dwarf's sessions are archived too.
if [ "${1:-}" = end ]; then
    . "$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd -P)/conf.sh" || exit 0
    path="$(python3 -I -c 'import json, sys
try:
    p = json.load(sys.stdin).get("transcript_path")
except ValueError:
    p = None
if isinstance(p, str) and p.endswith(".jsonl") and "\n" not in p:
    print(p)' 2>/dev/null)"
    if [ -n "$path" ] && mkdir -p "$SPIRA_ARCHIVE" 2>/dev/null; then
        printf '%s\n' "$path" >> "$SPIRA_ARCHIVE/heard.log" 2>/dev/null
    fi
    exit 0
fi

# A DWARF MUST NEVER SEE THIS OUTPUT. dwarf.sh exports SPIRA_DWARF into every session it
# calls, and this hook fires for every Claude session on the box. A dwarf that sees the
# latch block obeys it — it attaches a persistent Monitor, which holds its session open for
# the timeout after the work is done, blocking landing for as long as the lease is held.
# Worse, the Monitor's cursor advances as it reads, consuming the operator's verdicts and
# marking them delivered to a session that cannot act on them.
[ -n "${SPIRA_DWARF:-}" ] && exit 0

# RESOLVED FROM THIS FILE, NEVER FROM THE WORKING DIRECTORY. A session starts in whatever
# repository the operator is in, so cwd says nothing about where the harness is; conf.sh
# derives SPIRA_HOME from its own location, which is the only stable answer. It is also why
# the registered command must be an absolute path.
. "$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd -P)/conf.sh"

# NOR MUST A HARNESS THAT IS NOT IN FORCE. This hook is registered in the CLIENT's settings
# file, so it runs in every session on the box — and a second harness checkout that registers
# itself gets its banner printed into every one of the operator's real sessions alongside the
# real harness's. That happened: a second checkout kept for testing had registered itself on
# SessionStart and PostCompact, so each context reset printed two watcher tables and offered
# two sets of Monitor commands, the second pointing at fixture runtime paths whose state files
# do not exist — the duplicate-reader defect this file was just fixed for, arriving by a route
# the reader lock cannot see because the two harnesses have separate runtime directories.
#
# SPIRA_PROD IS THE HARNESS systemd ExecStarts FROM, which is the definition of in force. A
# checkout that is not it may be tested, landed and read; it may not print into the operator's
# sessions. Silent, because a second harness is a legitimate thing to have and a warning in
# every session is the noise this whole file exists to have replaced.
#
# AN UNSET PATH IS NEVER RESOLVED. uutils coreutils (Ubuntu 26.04's readlink) answers
# `readlink -f ''` with the CURRENT DIRECTORY and exit 0, where GNU fails — so an unset
# SPIRA_PROD became "the harness in force is wherever this hook happened to start", and the
# hook went silent for a reason that has nothing to do with which harness is in force.
_canon() { [ -n "$1" ] || return 0; readlink -f "$1" 2>/dev/null || printf '%s' "$1"; }
_prod="$(_canon "${SPIRA_PROD:-}")"
_home="$(_canon "${SPIRA_HOME:-}")"
[ -n "$_prod" ] && [ "$_home" != "$_prod" ] && exit 0

# THE PAYLOAD IS READ ONLY IF SOMETHING SENT ONE. The client pipes a JSON object in; a person
# running this by hand has a terminal on stdin, and a bare `cat` there blocks forever, holding
# the session start open until the hook's timeout expires.
payload=""
[ -t 0 ] || payload="$(cat 2>/dev/null || true)"
event="$(printf '%s' "$payload" | python3 -c 'import json,sys
try: print(json.load(sys.stdin).get("hook_event_name",""))
except Exception: print("")' 2>/dev/null)"

# SessionEnd has nothing to say and nowhere to say it — the context it would print into is
# the one going away. It is handled rather than refused so that registering it is harmless,
# but `release session-hook install` deliberately does not register it: with systemd owning the
# watchers there are no processes for a departing session to guarantee. Checked before the
# concierge block below too — a departing session is told of no subscription either.
[ "$event" = SessionEnd ] && exit 0

# THE CONCIERGE'S SESSION IS NAMED ONLY BY THE LAUNCHER, OR BY THE OPERATOR WITH
# `concierge.sh designate`; this hook never writes the record. SPIRA_CONCIERGE is inherited by
# every process the Concierge starts, so it says nothing about which session this is: the
# payload's session id is compared with the record, and any other id is refused and reported
# (law-a-designation-is-never-derived). The decision is spira-sub's.
WATCHD=watchd
MAIL=mail

_refuse() {
    local id="$1" src="$2" cwd="$3" rec="$4" rc err body
    if [ "$rec" = - ]; then rec="no session is recorded"; else rec="the record names $rec"; fi
    body="A SessionStart of a session the Concierge record does not name was refused.
session: $id
source: $src
cwd: $cwd
recorded Concierge session: ${rec#the record names }
The record is unchanged, so this session got no subscription or duty text and no hello.
To make it the Concierge's session, run from your own terminal: concierge.sh designate $id"
    [ "$src" = clear ] && body="$body
An in-client clear of the Concierge's session is not recorded; \`ensure-cockpit rotate\` is the way to a fresh session."
    err="$(printf '%s\n' "$body" | timeout "$SPIRA_SESSION_HOOK_CALL_SECS" "$MAIL" send operator --from "Concierge session hook <session-hook@spira>" \
        --subject "a session that is not the Concierge's started with SPIRA_CONCIERGE" --kind alert 2>&1 >/dev/null)"
    rc=$?
    if [ "$rc" -eq 0 ]; then
        printf 'This session is not recorded as the Concierge session (%s); the operator has been told.\n' "$rec"
    else
        printf 'This session is not recorded as the Concierge session (%s); the report to the operator could not be sent: %s\n' \
            "$rec" "$(printf '%s' "$err" | head -1)"
    fi
}

# `timeout 0` is no limit at all, so it is refused with the missing value.
_concierge="${SPIRA_CONCIERGE:-}"
if [ -n "$_concierge" ] && [[ ! ${SPIRA_SESSION_HOOK_CALL_SECS:-} =~ ^[1-9][0-9]*$ ]]; then
    printf 'SPIRA_SESSION_HOOK_CALL_SECS is missing or not a positive number of seconds; which session this is was not decided.\n'
    _concierge=""
fi

if [ -n "$_concierge" ]; then
    _vfile="$(mktemp 2>/dev/null || echo /dev/null)"
    _verdict="$(printf '%s' "$payload" | timeout "$SPIRA_SESSION_HOOK_CALL_SECS" spira-sub session-start --run "$SPIRA_RUN" 2>"$_vfile")"; _vrc=$?
    _verr="$(head -1 "$_vfile" 2>/dev/null)"; [ "$_vfile" != /dev/null ] && rm -f "$_vfile"
    if [ "$_vrc" -ne 0 ]; then
        printf 'Which session this is could not be decided (spira-sub session-start exit %s: %s); nothing was recorded or reported.\n' "$_vrc" "$_verr"
        _verdict=nothing
    fi
    _kind="$(printf '%s\n' "$_verdict" | sed -n 1p)"
    case "$_kind" in
        refused)
            _refuse "$(printf '%s\n' "$_verdict" | sed -n 2p)" "$(printf '%s\n' "$_verdict" | sed -n 3p)" \
                "$(printf '%s\n' "$_verdict" | sed -n 4p)" "$(printf '%s\n' "$_verdict" | sed -n 5p)"
            ;;
        own|own-hello)
            _standing='watch/# ask/# mail/concierge/# alarm/# round/# session/+/age/# test/+/red duty/concierge/# review/# rework/# release-run/#'
            _batched='pr/# issue/#'
            _batch=10m
            _sub="$(command -v spira-sub || printf spira-sub)"
            printf 'Deliveries reach you on their own, as channel events. Change what is delivered with spira-sub add|drop|list (with SPIRA_TOML=%s; `%s add -h`). Run `spira-sub list`; for each of %s it does not show, `spira-sub add <filter>`; for each of %s it does not show, `spira-sub add <filter> --batch %s`, and if it shows one of those delivered at once, `spira-sub set <id> --batch %s`. If it shows a filter that starts with concierge/, `spira-sub drop` its id.\n' \
                "${SPIRA_TOML:-}" "$_sub" "${_standing// /, }" "${_batched// /, }" "$_batch" "$_batch"
            # Open duties are read from the store, not the channel: a restart gives a DUE one again,
            # but a WAITING one is never published.
            if _duties="$(timeout "$SPIRA_SESSION_HOOK_CALL_SECS" duty list --owner concierge </dev/null 2>&1)"; then
                if [ -n "$_duties" ]; then
                    printf 'Your open duties (id owner state overdue condition deadline item text):\n%s\n' "$_duties"
                else
                    printf 'Your open duties: no open duties.\n'
                fi
            else
                printf 'duty list failed (exit %s): %s\n' "$?" "$(printf '%s' "$_duties" | head -1)"
            fi
            # The client drops an unregistered channel's events silently: an unacked hello is
            # what shows a compaction broke it.
            if [ "$_kind" = own-hello ]; then
                _herr="$(timeout "$SPIRA_SESSION_HOOK_CALL_SECS" spira-sub hello --as concierge </dev/null 2>&1 >/dev/null)" || {
                    _hrc=$?
                    printf 'spira-sub hello failed (exit %s): %s\n' "$_hrc" "${_herr//$'\n'/ }"
                }
            fi
            ;;
    esac
fi

# THE SOURCE IS NOT BRANCHED ON FOR THE STATUS OUTPUT, and that is deliberate. A SessionStart
# carries a `source` of `startup`, `resume`, `clear`, `compact` or `fork`, and every one of
# them is a context window that has just opened with no Monitor attached — which is the only
# condition the output below is about. Branching on it could only ever print less on some of
# them.
# A FAILED READ IS RETRIED, THEN SAID OUT LOUD. A manifest fault is deterministic and watchd
# names it as such, so it stays silent; any other failure (a box under load) is transient and
# must not drop the watchers block without a trace.
status=""; _wrc=1
_werr="$(mktemp 2>/dev/null || echo /dev/null)"
for _try in 1 2 3; do
    status="$("$WATCHD" status 2>"$_werr")"; _wrc=$?
    [ "$_wrc" -eq 0 ] && break
    grep -q 'manifest' "$_werr" 2>/dev/null && break
    sleep 0.3
done
_manifest_fault=0; grep -q 'manifest' "$_werr" 2>/dev/null && _manifest_fault=1
# The reason watchd gave, one line: "status failed" alone sends the reader to re-run it blind.
_wwhy="$(head -1 "$_werr" 2>/dev/null)"
[ "$_werr" != /dev/null ] && rm -f "$_werr"
if [ "$_wrc" -ne 0 ] && [ "$_manifest_fault" -eq 0 ]; then
    echo "## Spira watchers — status unavailable (watchd status failed${_wwhy:+: $_wwhy}); re-run: $WATCHD status"
    exit 0
fi

# `status` PRINTS SEVERAL THINGS AND ONLY THE FIRST IS A TABLE: one line per watcher under a
# header, then a blank line and any further block it has to add — DEGRADED when a probe
# failed, NOT INSTALLED when a row names something this installation has not configured. So
# the table is read as the region BETWEEN the header and the first blank line, and never as
# "everything after line one" — taking the tail of the whole output would sweep the `DEGRADED`
# heading and its `  <name>: <why>` lines in as rows, printing an unconfigured or blind watcher
# as one more entry in the table it is actually a call-out about.
rows="$(printf '%s\n' "$status" | awk 'NR==1 { next } /^[[:space:]]*$/ { exit } { print }')"
[ -n "$rows" ] || exit 0

# ONE LINE FOR THE SESSION MAILBOX — count only; marks nothing read; no Monitor instruction.
mail_line=""
if [ -n "${SPIRA_MAIL_SESSION_MAILBOX:-}" ]; then
    _mn="$("$MAIL" count "$SPIRA_MAIL_SESSION_MAILBOX" 2>/dev/null)" || _mn=0
    case "${_mn:-}" in *[!0-9]*|"") _mn=0 ;; esac
    if [ "$_mn" -gt 0 ]; then
        mail_line="You have $_mn unread messages — $MAIL list $SPIRA_MAIL_SESSION_MAILBOX --unread"
    fi
fi

# ONE LINE PER WATCHER, AND NOTHING ELSE. A fresh context window is the
# most expensive place text can go, and the session re-attaches with `watchd tail <name>`,
# which replays everything from its cursor anyway — so a preview of unread events here is paid
# twice. Each line is the watcher, its health, and its unread count; a DEGRADED one carries
# the reason `status` gave, because that is the half that says what to do. No peek, no
# prose. Scar: after one compaction this hook printed 38 lines of watcher backlog and a
# 409-line summary into a fresh context.
reason() { printf '%s\n' "$status" | awk -v n="$1" '/^DEGRADED$/ {f=1; next} f && /^[[:space:]]*$/ {exit} f { sub(/^[[:space:]]+/, ""); if (index($0, n": ") == 1) { print substr($0, length(n) + 3); exit } }'; }
echo "## Spira watchers — re-attach with: $WATCHD tail <name>"
printf '%s\n' "$rows" | while read -r name unit health unread _; do
    line="$name $health ($unit), $unread unread"
    [ "$health" = DEGRADED ] && line="$line — $(reason "$name")"
    printf '%s\n' "$line"
done
[ -n "$mail_line" ] && printf '%s\n' "$mail_line"
exit 0
