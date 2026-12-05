#!/usr/bin/env bash
#
# cockpit.sh — make the cockpit exist. Run it from anywhere, in any state, as often as you like.
#
#   cockpit.sh              build or repair the cockpit, then PUT YOU IN IT; safe to repeat
#   cockpit.sh resume       after a planned reboot (world.sh drain --reboot): lift the drain, then as above
#   cockpit.sh status       say what is there and change nothing
#   cockpit.sh --force      also clear a wedged tmux server that still holds live panes
#   cockpit.sh --no-attach  repair only (timers, scripts; implied when stdin is not a tty)
#
# WHY THIS IS AT THE ROOT. Everything below already existed — `rebuild` does the
# whole job and does it well. The problem was finding it. When the server dies the operator is
# looking for the thing that CREATES a cockpit, and the script that creates one is called
# "rebuild" and lives one directory down next to eleven others; `layout up` is the obvious
# guess and it is the wrong one, because its first line is `tmux has-session || exit 1` — it
# repairs a cockpit and cannot make one. So the recovery got assembled by hand, in the right
# order, under time pressure, twice.
#
# A control nobody can find is not a control. This file is the name you would guess, in the
# place you would look, and it is idempotent so there is never a question of whether it is
# safe to run — which is the other half of why the recovery was slow.
#
# IT PICKS BETWEEN TWO TOOLS, WHICH IS THE PART THAT WAS NOT WRITTEN DOWN.
#
#   rebuild   makes a cockpit from nothing, including after the server dies.
#   layout               ensure   heals one that is already up, touching nothing that is fine.
#
# Reaching for the wrong one is not harmless in either direction. `layout` cannot create:
# its first line is `tmux has-session || exit 1`. And `rebuild` on a HEALTHY cockpit runs
# `layout up`, which RESPAWNS the dashboard panes rather than leaving them — measured here:
# two runs in a row moved the panel and health panes from %4/%3 to %7/%6. Nothing is lost, but
# both dashboards restart, which is not what "run it again to be safe" should do.
#
# So: check first, then heal or rebuild. `layout ensure` is the idempotent path and is used
# whenever the cockpit is structurally intact — verified by running it against a healthy
# cockpit and confirming the pane ids did not move.
#
# WHY THE CHECK IS HERE AND NOT A CALL TO `layout ensure`. `ensure` exits 0 whether it healed
# a cockpit or found no session at all, so its exit code cannot decide anything.
#
# THE CONCIERGE IS PART OF "THE COCKPIT" AND LIVES ON A DIFFERENT SOCKET. concierge.sh runs
# `tmux -L <socket>`, so the concierge session is invisible to `tmux list-sessions` and to
# every check in rebuild — which is why rebuilding the cockpit used to leave the operator
# to start it by hand, having just run the one command that was supposed to restore
# everything. `concierge.sh start` is idempotent and scrubs its own environment, so it is
# simply run at the end of both paths.
set -uo pipefail

HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd -P)"
# `rebuild` and `layout` are compiled binaries on the release PATH now (sp-llbmi), not
# scripts under cockpit/ — bare name, never a constructed path.
command -v rebuild >/dev/null 2>&1 || { echo "cockpit: no 'rebuild' binary on PATH" >&2; exit 1; }

MODE=build; FORCE=0; ATTACH=1; RESUME=0
[ -t 0 ] && [ -t 1 ] || ATTACH=0
for a in "$@"; do
    case "$a" in
        status|probe|--status|--probe) MODE=probe ;;
        resume|--resume)               RESUME=1 ;;
        --force)                       FORCE=1 ;;
        --no-attach)                   ATTACH=0 ;;
        -h|--help) sed -n '2,9p' "$0" | sed 's/^# \?//'; exit 0 ;;
        *) echo "cockpit: unknown argument '$a'" >&2; exit 64 ;;
    esac
done

# THE LAYOUT SERVER IS THE DEFAULT SOCKET, WHEREVER THIS IS RUN FROM. Inside a tmux pane
# $TMUX names the server that owns the pane, and every bare `tmux` below — and in rebuild
# and layout — would act on THAT server. Run from the concierge's own session, that built a
# second cockpit on the concierge socket (2026-09-25). Remember where the caller is, for the
# attach at the end, then drop it.
CALLER_TMUX="${TMUX:-}"
unset TMUX TMUX_PANE

if [ "$MODE" = probe ]; then
    rebuild probe; _ck_probe_rc=$?
    [ -x "$HERE/concierge.sh" ] && bash "$HERE/concierge.sh" status 2>&1 | head -1
    exit "$_ck_probe_rc"
fi

# `resume` lifts only a drain that `world.sh drain --reboot` marked; any other world state is left as found.
if [ "$RESUME" = 1 ]; then
    command -v world.sh >/dev/null 2>&1 || { echo "cockpit: no 'world.sh' on PATH" >&2; exit 1; }
    if world.sh status 2>/dev/null | grep -q 'REBOOT-DRAIN'; then
        echo "cockpit: world drained for a planned reboot — resuming"
        world.sh resume 2>&1 | sed 's/^/  /'
    fi
fi

# ------------------------------------------------------------------------------------------
# THE ONE GUARD THIS ADDS: DO NOT LET THE OPERATOR KILL THE PANE THEY ARE SITTING IN.
#
# rebuild refuses to clear a wedged server that still holds live panes, and `--force` is
# the operator saying they have looked. But "I have looked" and "I am not inside it" are
# different claims, and only the first one is being made. Run `cockpit.sh --force` from a pane
# OF the wedged server and the kill takes this script's own shell with it: the command dies
# mid-run, having killed the thing it was repairing, and what the operator sees is a terminal
# that vanished for no stated reason.
#
# $TMUX is set inside a tmux pane and carries the socket path of the server that owns it.
# Comparing it to the socket rebuild would act on is the whole test. This is refused rather
# than warned about, because the failure is silent and immediate and there is a trivial
# alternative: run it from a terminal that is not tmux, or detach first.
# ------------------------------------------------------------------------------------------
if [ "$FORCE" = 1 ] && [ -n "$CALLER_TMUX" ]; then
    _ck_here="${CALLER_TMUX%%,*}"                     # $TMUX is <socket>,<pid>,<session>
    _ck_target="$(tmux display-message -p '#{socket_path}' 2>/dev/null || true)"
    [ -n "$_ck_target" ] || _ck_target="${TMUX_TMPDIR:-/tmp}/tmux-$(id -u)/default"
    if [ "$_ck_here" = "$_ck_target" ]; then
        echo "cockpit: refusing --force from inside the server it would clear." >&2
        echo "         This shell is a pane of $_ck_here; killing it kills this command." >&2
        echo "         Detach (prefix-d) and re-run, or run it from a terminal outside tmux." >&2
        exit 3
    fi
fi

# --- is the cockpit structurally there? ----------------------------------------------------
# The sessions come from COCKPIT_SESSIONS so this cannot disagree with rebuild, which reads
# the same key. The FIRST of them is the one holding the dashboards, and `cockpit` is the
# session that links them.
{ set +u; . "$HERE/spira/conf.sh" 2>/dev/null; set -u; } || true
SESSIONS="${COCKPIT_SESSIONS:-brain hunk chat}"
DASH_SESSION="${SESSIONS%% *}"

cockpit_intact() {
    tmux list-sessions >/dev/null 2>&1 || return 1
    local s
    for s in $SESSIONS cockpit; do
        tmux has-session -t "=$s" 2>/dev/null || return 1
    done
    # Both dashboards must be TAGGED AND PRESENT. A window with three panes but no @cockpit
    # tags is a split somebody made by hand, not a cockpit, and healing it is the right move.
    local tags; tags="$(tmux list-panes -t "${DASH_SESSION}:0" -F '#{@cockpit}' 2>/dev/null)"
    printf '%s\n' "$tags" | grep -qx health || return 1
    # The mail pane is part of the layout only when its program is installed, the same test
    # rebuild's verify applies. (A `panel` tag was checked here once; that pane was retired,
    # so the heal path was never taken and every run rebuilt and respawned both dashboards.)
    local mail="${COCKPIT_MAIL:-}"
    if [ -n "$mail" ] && command -v "${mail%% *}" >/dev/null 2>&1; then
        printf '%s\n' "$tags" | grep -qx mail || return 1
    fi
    return 0
}

# The concierge session, on its own `tmux -L` socket. Idempotent: it prints "already running"
# and changes nothing when it is up. Run on both paths, because a cockpit without it is the
# state the operator just had to fix by hand.
ensure_concierge() {
    local c="$HERE/concierge.sh"
    [ -x "$c" ] || { echo "  concierge: no concierge.sh at $c" >&2; return 0; }
    # CONCIERGE_RECOVER_HEADLESS: a claude that outlived its tmux server is replaced (resumed by
    # id) instead of refusing — the operator ran this to be put in a working cockpit, and a
    # printed recovery recipe is the hand step this command exists to remove.
    CONCIERGE_RECOVER_HEADLESS=1 bash "$c" start 2>&1 | sed 's/^/  /'
}

# THE SESSION PANE MUST BE A CLIENT OF THE CONCIERGE. Under Option A (concierge.sh) the
# untagged pane in brain:0 runs `concierge.sh here`, i.e. `tmux -L concierge attach`; claude
# itself lives on the concierge server, not under the pane. So the test is "is one of the
# concierge server's clients this pane's process or its child", never "does the pane carry a
# brief". After a reboot the pane came back a bare bash and nothing noticed.
CONC_SOCKET="${CONCIERGE_SOCKET:-concierge}"
session_pane() {
    tmux list-panes -t "${DASH_SESSION}:0" -F '#{@cockpit}|#{pane_id}' 2>/dev/null \
        | awk -F'|' '$1==""{print $2; exit}'
}
pane_is_concierge_client() {
    local pid q c
    pid="$(tmux display-message -p -t "$1" '#{pane_pid}' 2>/dev/null)"; [ -n "$pid" ] || return 1
    for c in $(tmux -L "$CONC_SOCKET" list-clients -F '#{client_pid}' 2>/dev/null); do
        [ "$c" = "$pid" ] && return 0
        q="$(awk '{print $4}' "/proc/$c/stat" 2>/dev/null)"
        [ "$q" = "$pid" ] && return 0
    done
    return 1
}
ensure_session_pane() {
    local p; p="$(session_pane)"
    if [ -z "$p" ]; then
        # The pane exits when its concierge client does; layout ensure reopens it.
        layout ensure --now 2>&1 | sed 's/^/  /'
        p="$(session_pane)"
        [ -n "$p" ] || { echo "  session pane: none in ${DASH_SESSION}:0 and ensure did not reopen it" >&2; return 1; }
    fi
    if pane_is_concierge_client "$p"; then echo "  session pane: attached to the concierge"; return 0; fi
    [ -x "$HERE/concierge.sh" ] || { echo "  session pane: no concierge.sh" >&2; return 1; }
    tmux respawn-pane -k -t "$p" "$HERE/concierge.sh here" 2>/dev/null || { echo "  session pane: respawn failed" >&2; return 1; }
    local i; for i in 1 2 3 4 5 6 7 8 9 10; do
        pane_is_concierge_client "$p" && { echo "  session pane: attached to the concierge (respawned)"; return 0; }
        sleep 0.5
    done
    echo "  session pane: respawned but no concierge client appeared" >&2; return 1
}

# PUT THE OPERATOR IN IT. Printing an attach command and exiting left him, after a reboot,
# with a healthy cockpit that nobody was looking at while he sat in the concierge's own
# server. Already on the layout server: switch this client. Anywhere else (a plain terminal,
# or inside the concierge's socket): attach with TMUX unset, so it is a real client of the
# layout server rather than a refused nested attach.
attach_operator() {
    [ "$ATTACH" = 1 ] || { echo "cockpit: ready — attach with  tmux attach -t cockpit"; return 0; }
    local here="${CALLER_TMUX%%,*}" layout
    layout="$(tmux display-message -p -t "=cockpit" '#{socket_path}' 2>/dev/null)"
    if [ -n "$CALLER_TMUX" ] && [ "$here" = "$layout" ]; then
        exec env TMUX="$CALLER_TMUX" tmux switch-client -t "=cockpit"
    fi
    exec tmux attach -t "=cockpit"
}

if [ "$FORCE" != 1 ] && cockpit_intact; then
    echo "cockpit: already up — healing in place (no dashboards respawned)"
    # The concierge first: the session pane is a client of it, and a pane opened onto a
    # concierge that is not there exits at once and leaves the cockpit without it.
    ensure_concierge
    layout ensure --now 2>&1 | sed 's/^/  /'
    ensure_session_pane || echo "cockpit: WARNING — the session pane is not attached to the concierge (see above)" >&2
    attach_operator
    exit 0
fi

# Not intact (or --force): rebuild is the one that can make a cockpit from nothing. It also
# scrubs the session-identity variables before forking a server — a tmux server keeps the
# environment it was started with for the life of every pane it ever opens — which is the
# other reason this delegates rather than reimplementing the steps.
_ck_args=()
[ "$FORCE" = 1 ] && _ck_args+=(--force)
rebuild "${_ck_args[@]}"; _ck_rc=$?
# Not `exec`: the concierge still has to be started, and it is the half of "the cockpit" that
# rebuild cannot see.
ensure_concierge
[ "$_ck_rc" = 0 ] || cockpit_intact || { echo "cockpit: rebuild failed (rc $_ck_rc); not attaching" >&2; exit "$_ck_rc"; }
ensure_session_pane || echo "cockpit: WARNING — the session pane is not attached to the concierge (see above)" >&2
attach_operator
exit "$_ck_rc"
