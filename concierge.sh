#!/usr/bin/env bash
#
# concierge.sh — the single Remote Control session the operator talks to from their phone.
#
#   concierge.sh start [--opening-prompt-file F] [--model M]
#                          launch it in tmux for the phone (idempotent; converges if running);
#                          F is the session's opening prompt, used only on a fresh start; M
#                          replaces the resumed session's own model, or the persona's
#   concierge.sh here      attach to the running session (start first if needed)
#   concierge.sh attach    attach locally
#   concierge.sh designate <id>  record that session as the Concierge's (operator's terminal only)
#   concierge.sh brief     render the system prompt and print its path; change nothing
#     overlay without cd:  claude ... --append-system-prompt-file "$(concierge.sh brief)"
#   concierge.sh status    is it up
#   concierge.sh wake "<text>"  one try to type a prompt into the session; exits 75 if the input line is busy
#   concierge.sh stop      kill it
#
# WHY ONE SESSION AND NOT SEVERAL
# -------------------------------
# The pattern is Yegge's Seneschal: "The mobile Claude app lets you see your
# /remote-control sessions, and I designated the Seneschal as my single remote control
# session. I talk to the Seneschal on the phone, who in turn talks to everyone else."
#
# One concierge, not a repo-by-repo list, because the phone is a narrow surface and the
# useful thing to reach from it is the session holding cross-repo context — the wiki,
# CLAUDE.md and the statute book. It reaches Spira through beads; it does not become a
# second control plane.
#
# WHY tmux AND NOT systemd
# ------------------------
# Remote Control needs an interactive session with a TTY. Every dwarf on this box already
# runs this way, and tmux means the operator can attach to the same session locally and see
# exactly what the phone sees.
#
# WHY IT RUNS FROM THE HOME CHECKOUT
# ----------------------------------
# The cwd decides which CLAUDE.md, which hooks and which project memory it loads. From
# there it gets the operator's own conventions, their session-start list and their guards.
#
# THE COCKPIT SESSION PANE
# ------------------------
# The cockpit's session pane (top-left) shows the concierge via Option A: a pane running
# `concierge.sh here`, which does `start` then `exec tmux -L concierge attach`. The inner
# (concierge) tmux sits on its own socket; the outer (cockpit) tmux is the layout server.
# Both use the same Ctrl-b prefix — Ctrl-b Ctrl-b sends prefix to the outer session when
# the operator is interacting with the inner. This is standard nested-tmux and the pane
# is fully usable. The concierge keeping its own socket preserves the Remote Control name
# (`--remote-control concierge`) and the kill/restart lifecycle independently of the layout.
#
# WHY IT IS COMPOSED FROM A RUNE
# -------------------------------
# It was not, and that was the defect. A dwarf is called with a brief, a statute book and a
# model resolved from a file somebody maintains; this session got a working directory and the
# `claude` binary. The operator, 2026-09-12: "when we spin up dwarves, they come with a system
# prompt and a set of overlays. you don't. i think that's the defect here."
#
# It was not a difference of degree. `render_memories` — the function that renders the `law-`
# memories in full — is called from `dwarf.sh` and from nowhere else, so brain's CLAUDE.md,
# which says the harness "injects a `# Memories in force` section into every agent session at
# call", described dwarves only. The statute that the harness checkout is production had been
# in force for weeks and had never been delivered to the session that kept violating it.
#
# So `runes/concierge.rune` and `runes/concierge.md` now define this session exactly as
# `builder.rune` defines a Warden, and what follows renders them. The one property that
# makes the concierge different is declared in the rune rather than arranged: RUNE_CALL is
# `operator`, and `spira_task_runes` / `spira_reactive_runes` both refuse to hand it to the
# sentinel. Nothing but a human starts this.
set -uo pipefail

# lib.sh AND NOT conf.sh ALONE. conf.sh resolves configuration; the helpers this file needs —
# `rune_get` to read the persona and `render_memories` to render the statute book — live in
# lib.sh, which sources conf.sh itself. Sourcing only conf.sh left both as "command not
# found", and the refusal below caught it on the first run, which is what the refusal is for.
# `|| exit 1`: lib.sh RETURNS rather than exits when conf.sh refuses (an unset SPIRA_TOML, a
# layer that names no file), and carrying on from there left every subcommand to die on
# whichever unbound variable came first (sp-p35wed).
. "$(cd "$(dirname "${BASH_SOURCE[0]}")/spira" && pwd -P)/lib.sh" || exit 1
SESSION="${CONCIERGE_SESSION:-concierge}"
SOCKET="${CONCIERGE_SOCKET:-concierge}"
BRAIN="${SPIRA_WIKI:-$SPIRA_REPO}"
RUNE="${CONCIERGE_RUNE:-concierge}"
spira_require claude tmux || exit 1

TM="tmux -L $SOCKET"
SCOPE_UNIT="spira-concierge-session"
TMUX_UNIT_PREFIX="spira-concierge-tmux"
TMUX_UNIT_FILE="$SPIRA_RUN/concierge-tmux.unit"
CLAUDE_EXITED="$SPIRA_RUN/concierge-claude-exited"
SCOPE_FREE_DEADLINE="${CONCIERGE_SCOPE_FREE_DEADLINE:-10}"
LAUNCH_SETTLE="${CONCIERGE_LAUNCH_SETTLE:-3}"

# compose_brief -> path of the rendered system prompt, or non-zero with a reason on stderr.
#
# The same two-part shape dwarf.sh uses: the persona's markdown with `{{...}}` placeholders
# substituted, then the statute book appended whole.
#
# THE LAUNCHERS PASS THE CONTENT VIA `--append-system-prompt`, not `--append-system-prompt-file`.
# `--append-system-prompt-file` was not honoured by earlier versions; the launchers keep the
# content form so they are not coupled to which version fixed it. For manual use, see usage.
#
# The statute book is tens of kilobytes. For `here`, the brief passes as "$(cat "$BRIEF")":
# bash expands it before exec, so the content arrives as a single argument without a shell
# layer in between. For `start`, the command goes through `tmux new-session` as a STRING —
# two rounds of shell quoting would corrupt a statute containing a quote or a backtick.
# Instead, `start` writes a launcher script using `printf '%q'` to embed the content, and
# tmux runs the script.
#
# A MISSING BRIEF IS A REFUSAL, NOT A DEGRADED START. A concierge launched without its brief
# is the exact session this file exists to stop shipping: it looks identical to a working one
# from outside, and the way anybody finds out is the next violated statute.
compose_brief() {
    # Written verbatim, never resolved: the link follows each activation, the directory behind it does not.
    [ -n "${SPIRA_RELEASE:-}" ] || {
        echo "concierge: SPIRA_RELEASE is not set — start it from concierge.service, whose unit sets it" >&2
        return 1
    }
    local md="$SPIRA_HOME/runes/$RUNE.md" out statutes n
    local bead_tool="bead.sh"
    local wiki_clause=""
    [ -n "${SPIRA_WIKI:-}" ] && wiki_clause=" It is the brain wiki — read its \`CLAUDE.md\` first; it governs over anything here that disagrees. Brain carries no copy of the harness."
    [ -f "$md" ] || { echo "concierge: no brief at $md" >&2; return 1; }

    # `law-` unless the rune says otherwise — the same key builder and ops declare, read the
    # same way, so the concierge cannot end up reading a different book from the one its
    # persona file asks for.
    # THE CORE SET COMES FROM THE PERSONA, not from the box. An operator session and a builder
    # need different statutes in full text; the rest arrive as an index either way. See
    # RUNE_STATUTE_CORE in the rune for which ones and why.
    #
    # PLUS THIS INSTALLATION'S OWN (sp-crr3n): SPIRA_STATUTE_CORE_LOCAL names slugs that never
    # ship with the rune — this operator's own repositories, labels or preferences
    # (law-harness-ships-mechanism-not-inventory) — appended to the persona's core exactly the
    # way dwarf's statutes() does it. A local slug the database lacks is demoted to the index
    # the same as any other unresolved core slug; see the refusal check just below.
    local core_local="${SPIRA_STATUTE_CORE_LOCAL:-}" core_persona core_merged
    core_persona="$(rune_get "$RUNE" RUNE_STATUTE_CORE "")"
    case "$core_persona,$core_local" in
        ,) core_merged="" ;;
        *,) core_merged="$core_persona" ;;
        ,*) core_merged="$core_local" ;;
        *) core_merged="$core_persona,$core_local" ;;
    esac
    statutes="$(SPIRA_REPO="$SPIRA_RELEASE" render_memories \
        "$(rune_get "$RUNE" RUNE_MEMORY_PREFIXES law-)" "" \
        "$core_merged")" || statutes=""
    if [ -z "$statutes" ]; then
        # render_memories swallows the read's stderr, so empty output means either "the book
        # could not be reached" or "it answered and holds nothing", which call for opposite
        # diagnoses. One content read tells them apart before either is reported.
        local read_err
        if ! read_err="$(spira-lc content memories --json 2>&1 >/dev/null)"; then
            echo "concierge: cannot reach the statute book: $read_err" >&2
            return 1
        fi
        echo "concierge: the statute book rendered empty — refusing to start without it" >&2
        echo "  check: $SPIRA_RELEASE/rule.sh list" >&2
        return 1
    fi
    n="$(grep -c '^## ' <<<"$statutes" 2>/dev/null || printf 0)"

    out="$SPIRA_RUN/concierge-brief.md"
    mkdir -p "$SPIRA_RUN" 2>/dev/null
    {
        sed -e "s|{{CWD}}|$BRAIN|g" \
            -e "s|{{SPIRA_HOME}}|$SPIRA_RELEASE/spira|g" \
            -e "s|{{COCKPIT}}|$SPIRA_COCKPIT|g" \
            -e "s|{{ASK}}|mail|g" \
            -e "s|{{RULE}}|$SPIRA_RELEASE/rule.sh|g" \
            -e "s|{{DB}}|$SPIRA_DB|g" \
            -e "s|{{STATUTE_COUNT}}|$n|g" \
            -e "s|{{DEADLINE}}||g" \
            -e "s|{{BEAD}}|$bead_tool|g" \
            -e "s|{{WIKI_CLAUSE}}|$wiki_clause|g" \
            "$md"
        printf '\n# Memories in force\n\n%s\n' "$statutes"
    } > "$out" || return 1

    # A DECLARED CORE SET THAT RENDERS NOTHING IN FULL IS A TYPO, NOT A CONFIGURATION.
    # render_memories matches core slugs EXACTLY and silently demotes anything it does not
    # recognise to the index tier, so one mistyped or retired slug costs that statute its full
    # text and says nothing. All of them mistyped costs the whole point of the persona, and the
    # brief still looks complete: 24KB, every placeholder filled, the law apparently present.
    # core_merged, not a fresh RUNE_STATUTE_CORE read: a core made up entirely of
    # SPIRA_STATUTE_CORE_LOCAL slugs demotes the same way an empty RUNE_STATUTE_CORE would,
    # and must refuse the same way.
    if [ -n "$core_merged" ] && ! grep -q '^## law-' "$out"; then
        echo "concierge: a core statute (RUNE_STATUTE_CORE or SPIRA_STATUTE_CORE_LOCAL) is declared but no statute rendered in full" >&2
        echo "  every slug in it was demoted to the index — check them against:" >&2
        echo "  $SPIRA_RELEASE/rule.sh list" >&2
        return 1
    fi

    # THE PLACEHOLDER CHECK IS THE POINT OF DOING THIS IN A FUNCTION. An unsubstituted
    # `{{ASK}}` is not a cosmetic flaw — it is a command line the session will try to run,
    # and the failure arrives hours later as "the concierge does not escalate anything".
    if grep -q '{{[A-Z_]*}}' "$out"; then
        echo "concierge: brief still holds unsubstituted placeholders — refusing to start:" >&2
        grep -o '{{[A-Z_]*}}' "$out" | sort -u | sed 's/^/  /' >&2
        return 1
    fi
    printf '%s' "$out"
}

# brief_summary <path> [model] -> the one line both launchers print about what they composed.
#
# ONE FUNCTION BECAUSE TWO COPIES DISAGREED IMMEDIATELY. `here` grew its own inline `grep -c`
# and the quoting came out wrong, so it reported "0 statutes in full" about a brief holding
# twenty — a number that would have been believed, because a launcher reporting on itself is
# exactly the reading nobody goes behind.
brief_summary() {
    printf 'concierge: %s statutes in full, %s bytes%s\n' \
        "$(grep -c '^## law-' "$1" 2>/dev/null || printf '?')" \
        "$(wc -c < "$1" 2>/dev/null || printf '?')" \
        "${2:+, $2}"
}

# concierge_resume_id -> the recorded session id when BRAIN matches, else empty.
# Warns to stderr when a file exists but the cwd changed (orphaned conversation),
# or when the file is absent (so a silent empty resume is not confused with a broken recorder).
concierge_resume_id() {
    local sf="$SPIRA_RUN/concierge-session" stored_id stored_cwd
    if [ ! -f "$sf" ]; then
        printf 'concierge: no session file (%s) — starting fresh\n' "$sf" >&2
        return 0
    fi
    { IFS= read -r stored_id && IFS= read -r stored_cwd; } < "$sf" || return 0
    [ -n "$stored_id" ] || return 0
    if [ "$stored_cwd" != "$BRAIN" ]; then
        printf 'concierge: last session was in %s (now %s) — starting empty\n' \
            "$stored_cwd" "$BRAIN" >&2
        return 0
    fi
    printf '%s' "$stored_id"
}

# concierge_record <session-id> -> rewrite the record to name that id in BRAIN, the id it
# replaces kept as `previous:`. The launcher and `designate` are the only writers.
concierge_record() {
    local sf="$SPIRA_RUN/concierge-session" prev tmp
    prev="$(sed -n '1p' "$sf" 2>/dev/null)"
    mkdir -p "$SPIRA_RUN" || return 1
    tmp="$sf.$$"
    {
        printf '%s\n%s\n' "$1" "$BRAIN"
        [ -n "$prev" ] && [ "$prev" != "$1" ] && printf 'previous:%s\n' "$prev"
        true
    } > "$tmp" && mv -f "$tmp" "$sf" || { rm -f "$tmp"; return 1; }
}

# concierge_claude_ancestor -> "<pid> <argv0>" of the nearest ancestor whose argv[0] is claude.
# Climbs by pid from this process's parent to pid 1: a tool's shell sits between the client and
# the command. CONCIERGE_PROC is the /proc to read (a fixture's, in tests). Non-zero 2 when
# the chain cannot be read.
concierge_claude_ancestor() {
    local root="${CONCIERGE_PROC:-/proc}" pid="$PPID" argv0 stat
    while [ -n "$pid" ] && [ "$pid" -gt 1 ] 2>/dev/null; do
        argv0=""
        IFS= read -r -d '' argv0 < "$root/$pid/cmdline" 2>/dev/null || true
        if [ "${argv0##*/}" = claude ]; then
            printf '%s %s' "$pid" "$argv0"
            return 0
        fi
        stat="$(cat "$root/$pid/stat" 2>/dev/null)" || { printf '%s' "$pid"; return 2; }
        stat="${stat##*) }"
        set -- $stat
        pid="${2:-}"
    done
    return 1
}

# concierge_transcript_path <session-id> -> path to that session's transcript, or empty.
# Searched by id across every project directory rather than composed from BRAIN's own slug:
# the client's slugging rule already lives in one place (`sweep.archive`'s slug), and matching
# by id instead of reproducing that rule here cannot drift from it.
concierge_transcript_path() {
    find "$SPIRA_TOKEN_PROJECTS" -name "$1.jsonl" -print -quit 2>/dev/null
}

# concierge_session_model <session-id> -> the model of that session's last real answer, or empty.
# `<synthetic>` marks the rows the client writes itself for errors and interrupts.
concierge_session_model() {
    local transcript
    transcript="$(concierge_transcript_path "$1")"
    [ -n "$transcript" ] || return 0
    python3 -I - <(tail -n 500 "$transcript") <<'PY'
import json, sys
model = ""
for line in open(sys.argv[1], "rb"):
    try:
        row = json.loads(line)
        if row["type"] == "assistant" and row["message"]["model"] != "<synthetic>":
            model = row["message"]["model"]
    except (ValueError, KeyError, TypeError):
        pass
sys.stdout.write(model)
PY
}

# concierge_live_pid <session-id> -> pid holding that session id, or non-zero.
#
# IDENTITY IS THE OPEN TRANSCRIPT, NOT ARGV (sp-epe0m). A bare `claude --resume` resolved via
# the picker never puts the id in argv, so an argv-only holder check misses it; the client
# keeps the transcript file open for as long as it runs, which argv cannot dodge. argv0 is
# still checked below to narrow to a claude process (law-a-pattern-match-is-not-an-identity-check).
concierge_live_pid() {
    local sid="$1" transcript f pid
    transcript="$(find "$SPIRA_TOKEN_PROJECTS" -name "$sid.jsonl" -print -quit 2>/dev/null)"
    [ -n "$transcript" ] || return 1
    for f in /proc/*/cmdline; do
        pid="${f%/cmdline}"; pid="${pid##*/}"
        case "$pid" in *[!0-9]*) continue ;; esac
        [ "$pid" = "$$" ] && continue
        # guard the read: the glob races process exit, and the shell's own error precedes tr's.
        [ -r "$f" ] || continue
        # argv0 STILL NARROWS TO A claude EXECUTABLE. The open-file check alone would match a
        # `tail -F` of the transcript just as readily; requiring both is a stronger identity
        # check than either alone (law-a-pattern-match-is-not-an-identity-check).
        local argv0 args fd link
        args="$( { tr '\0' '\n' < "$f"; } 2>/dev/null )" || continue
        argv0="${args%%$'\n'*}"
        [ "${argv0##*/}" = claude ] || continue
        for fd in /proc/"$pid"/fd/*; do
            link="$(readlink "$fd" 2>/dev/null)" || continue
            [ "$link" = "$transcript" ] || continue
            printf '%s' "$pid"
            return 0
        done
    done
    return 1
}

# concierge_fd_holders <path> -> pids with the given file open, one per line.
# /proc/*/fd rather than lsof/fuser: neither is guaranteed installed, and this is exact — the
# same reasoning as concierge_live_pid, applied to an open file instead of an argv.
concierge_fd_holders() {
    local target="$1" pid fd link
    [ -e "$target" ] || return 0
    for fd in /proc/[0-9]*/fd/*; do
        [ -e "$fd" ] || continue
        link="$(readlink "$fd" 2>/dev/null)" || continue
        [ "$link" = "$target" ] || continue
        pid="${fd#/proc/}"; pid="${pid%%/*}"
        [ "$pid" = "$$" ] && continue
        printf '%s\n' "$pid"
    done
}

# tmux_shim_dir / write_tmux_shim -> a directory holding a `tmux` that adds -w to
# `load-buffer`, on the launcher's PATH only.
#
# CLAUDE CODE COPIES A MOUSE SELECTION WITH `tmux load-buffer -` (no -w). That fills only the
# buffer of the tmux server the copy ran against — here, the concierge's OWN nested socket,
# short of the operator's real terminal. `-w` additionally forwards the buffer via the
# terminal's OSC 52 escape, which the outer (cockpit/layout) server only relays when its own
# `set-clipboard` is on (see cockpit/layout.sh apply_clipboard_mode) — the two-part fix, and
# either half alone does nothing.
#
# A SHIM DIRECTORY ON THE LAUNCHER'S PATH, NOT A BOX-WIDE FILE. A `tmux` dropped in
# ~/.local/bin rewrites `load-buffer` for every tmux invocation on the box, concierge or not.
# Confining the shim to a directory added to PATH only inside the launcher script — and
# guarding it on SPIRA_CONCIERGE=1 besides — means nothing outside this one session's claude
# process ever sees a different `tmux` than the one already installed.
tmux_shim_dir() { printf '%s' "$SPIRA_RUN/concierge-tmux-shim"; }

# The session's own hooks: PreToolUse refuses a raw PR against a registered repo
# (hooks/concierge-raw-pr-fence.sh) and shows the statutes governing a decision command
# first (hooks/statute-check-hook.sh), which PostCompact tells of a compaction. The channel plugin
# is installed disabled and enabled only here, so no other session on the box starts its server.
session_settings() {
    python3 -c '
import json, sys
h = lambda p, t: [{"hooks": [{"type": "command", "command": p, "timeout": t}]}]
print(json.dumps({"hooks": {
    "PreToolUse": [{"matcher": "Bash", "hooks": h(sys.argv[1] + "/concierge-raw-pr-fence.sh", 30)[0]["hooks"] + h(sys.argv[1] + "/statute-check-hook.sh", 30)[0]["hooks"]}],
    "PostCompact": h(sys.argv[1] + "/statute-check-hook.sh --compacted", 30)},
    "enabledPlugins": {"spira-sub@spira": True}}))' \
        "$SPIRA_RELEASE/spira/hooks"
}

write_tmux_shim() {
    local dir real
    dir="$(tmux_shim_dir)"
    real="$(command -v tmux)" || { echo "concierge: no tmux on PATH to shim load-buffer" >&2; return 1; }
    mkdir -p "$dir" || return 1
    cat > "$dir/tmux" <<SHIM || return 1
#!/usr/bin/env bash
if [ "\${SPIRA_CONCIERGE:-}" = 1 ] && [ "\${1:-}" = load-buffer ]; then
    shift
    exec "$real" load-buffer -w "\$@"
fi
exec "$real" "\$@"
SHIM
    chmod +x "$dir/tmux" || return 1
    printf '%s' "$dir"
}

# concierge_stray_holders -> pids of live processes registered under `--remote-control
# $SESSION` other than the one this socket manages, one per line.
#
# THE GAP concierge_live_pid DOESN'T COVER. That check finds a process holding the RECORDED
# resume id; it finds nothing for a process that was never resumed. A bare `claude
# --remote-control concierge` typed by hand in a dead cockpit pane holds no resume id, so it
# is invisible to the convergence check above and answers to the same Remote Control name
# and the same phone session list as the managed one (sp-rig42). This scans for the NAME
# instead of an id, wherever the process is running.
concierge_stray_holders() {
    local managed f pid args
    managed="$($TM list-panes -t "$SESSION" -F '#{pane_pid}' 2>/dev/null | head -1)"
    for f in /proc/*/cmdline; do
        pid="${f%/cmdline}"; pid="${pid##*/}"
        case "$pid" in *[!0-9]*) continue ;; esac
        [ "$pid" = "$$" ] && continue
        [ -n "$managed" ] && [ "$pid" = "$managed" ] && continue
        [ -r "$f" ] || continue
        args="$(tr '\0' '\n' < "$f" 2>/dev/null)" || continue
        printf '%s\n' "$args" | awk -v s="$SESSION" '
            $0 == "--remote-control" { want = 1; next }
            want { if ($0 == s) found = 1; want = 0 }
            END  { exit !found }
        ' || continue
        printf '%s\n' "$pid"
    done
}

# free_session_scope: a scope lives while any process is in it, so what an earlier session
# left behind keeps the name taken and every new launch dies "already loaded". With no `claude`
# in it, its members are moved (never signalled) into a scope of their own; a scope with a
# `claude` is left alone. The wait for the name is the unit manager's signal, under a deadline.
free_session_scope() {
    local scope="$SCOPE_UNIT.scope" state procs pid path moved=""
    state="$(systemctl --user show "$scope" -p ActiveState --value 2>/dev/null)"
    case "$state" in
    active|activating|deactivating) ;;
    failed) systemctl --user reset-failed "$scope" 2>/dev/null; return 0 ;;
    *) return 0 ;;
    esac
    local -a pids=()
    procs="$(busctl --user call org.freedesktop.systemd1 /org/freedesktop/systemd1 \
        org.freedesktop.systemd1.Manager GetUnitProcesses s "$scope" 2>/dev/null |
        grep -oE '"/[^"]*" [0-9]+ ' | awk '{print $2}')"
    for pid in $procs; do
        [ "$(cat "/proc/$pid/comm" 2>/dev/null)" = claude ] && return 0
        pids+=("$pid")
    done
    path="/org/freedesktop/systemd1/unit/$(printf '%s' "$scope" | sed 's/-/_2d/g; s/\./_2e/g')"
    coproc MON { exec timeout "$SCOPE_FREE_DEADLINE" busctl --user monitor \
        --match "type='signal',path='$path',member='PropertiesChanged'" 2>/dev/null; }
    if [ ${#pids[@]} -gt 0 ]; then
        echo "concierge: $scope holds no claude, only ${#pids[@]} process(es) an earlier session left; moving them aside" >&2
        busctl --user --quiet call org.freedesktop.systemd1 /org/freedesktop/systemd1 \
            org.freedesktop.systemd1.Manager StartTransientUnit 'ssa(sv)a(sa(sv))' \
            "spira-concierge-leftovers-$(cat /proc/sys/kernel/random/uuid).scope" fail 1 PIDs au "${#pids[@]}" "${pids[@]}" 0 \
            || { [ -z "${MON_PID:-}" ] || kill "$MON_PID" 2>/dev/null; echo "concierge: could not move the leftovers out of $scope" >&2; return 1; }
    else
        systemctl --user stop "$scope" 2>/dev/null
    fi
    while :; do
        state="$(systemctl --user show "$scope" -p ActiveState --value 2>/dev/null)"
        case "$state" in
        inactive|"") moved=1; break ;;
        failed) systemctl --user reset-failed "$scope" 2>/dev/null; moved=1; break ;;
        esac
        read -r -u "${MON[0]}" _ || break
    done
    [ -z "${MON_PID:-}" ] || kill "$MON_PID" 2>/dev/null
    [ -n "$moved" ] || { echo "concierge: $scope is still held after $SCOPE_FREE_DEADLINE seconds" >&2; return 1; }
}

case "${1:-status}" in

start)
    OPENING_PROMPT=""
    MODEL_FLAG=""
    shift
    while [ $# -gt 0 ]; do
        case "$1" in
        --opening-prompt-file)
            [ $# -ge 2 ] || { echo "concierge: --opening-prompt-file needs a path" >&2; exit 2; }
            [ -f "$2" ] && [ -r "$2" ] || { echo "concierge: --opening-prompt-file: '$2' is not a readable file" >&2; exit 2; }
            OPENING_PROMPT="$(cat "$2")"
            [ -n "$OPENING_PROMPT" ] || { echo "concierge: --opening-prompt-file: '$2' is empty" >&2; exit 2; }
            shift 2 ;;
        --model)
            [ -n "${2:-}" ] || { echo "concierge: --model needs a model id" >&2; exit 2; }
            MODEL_FLAG="$2"
            shift 2 ;;
        *) echo "concierge: start: unexpected argument '$1' (only --opening-prompt-file <path> and --model <id> are taken)" >&2; exit 2 ;;
        esac
    done
    # The launcher's release (sp-31gtu): the session's gates, dwarves and panes build PATH from
    # it, so a start without it is refused here rather than failing later, one tool at a time.
    [ -n "${SPIRA_RELEASE:-}" ] || {
        echo "concierge: SPIRA_RELEASE is not set — start it from concierge.service, whose unit sets it" >&2
        exit 1
    }
    # SPIRA_TOML RIDES INTO THE SESSION THE SAME WAY (sp-p35wed): every shell and subagent the
    # Concierge starts resolves config from it.
    # No check here: conf.sh already refused, and the source line above exited, if it is unset
    # or any layer names no file — so by now it holds the value this process resolved (the
    # unit's, or a suite's base:override layers), handed on verbatim and never defaulted
    # (law-a-config-value-has-no-fallback).
    # THE SESSION HOOK IS ENSURED ON EVERY start, not only the first — this is also what the
    # `concierge.ensure` task starts, so "start (and restart)" is the same code path. Runs
    # before the already-running check below so a concierge already up still gets it repaired.
    # `release session-hook install` is itself idempotent (writes the client's settings file
    # only on change), so this costs nothing in the steady state. FAILS LOUDLY RATHER THAN
    # START DEGRADED: a concierge up without this hook looks identical to one with it until
    # the first compaction opens a context with no Monitor attached and nothing arms one.
    #
    # NO SPIRA_HOME OVERRIDE, ANY MORE (sp-7jr34). It used to be pinned to THIS FILE'S OWN
    # LOCATION so the registration never depended on whatever runes a caller was composing
    # a brief from — but that also pinned the registered command to whichever release
    # happened to invoke this, which is exactly how 27 sha-pinned entries accumulated, one per
    # activation. `release session-hook install` addresses the hook through `current` itself,
    # never through its own caller's location, so there is nothing left here to override.
    if ! release session-hook install; then
        echo "concierge: could not register the SessionStart hook — refusing to start without it" >&2
        exit 1
    fi

    START_LOCK_WAIT="${CONCIERGE_START_LOCK_WAIT:-30}"
    exec 9>"$SPIRA_RUN/concierge-start.lock"
    flock -w "$START_LOCK_WAIT" 9 || {
        echo "concierge: another start still held $SPIRA_RUN/concierge-start.lock after $START_LOCK_WAIT seconds" >&2
        exit 1
    }
    if $TM has-session -t "$SESSION" 2>/dev/null; then
        # remain-on-exit keeps the session after its client dies, so has-session alone cannot
        # tell a running concierge from a corpse; a dead pane is cleared and started below.
        if [ "$($TM list-panes -t "$SESSION" -F '#{pane_dead}' 2>/dev/null | head -1)" != 1 ]; then
            echo "concierge: already running (tmux -L $SOCKET attach -t $SESSION)"
            exit 0
        fi
        echo "concierge: pane is dead — clearing it and starting again"
        $TM kill-session -t "$SESSION" 2>/dev/null
    fi
    # THE SINGLETON GUARD (sp-rig42). has-session above only sees THIS socket. A second
    # concierge started by hand — the recurring hazard: a bare `claude --remote-control
    # concierge` typed into a dead cockpit pane — runs on a different tmux server entirely
    # and is invisible to that check. It still answers to the Remote Control name, so the
    # phone shows one session and the operator has no way to tell which one they are
    # talking to; the mail wake always reaches THIS socket's session and never that one.
    # Refuse rather than start a third session into the same confusion.
    _stray="$(concierge_stray_holders)"
    if [ -n "$_stray" ]; then
        printf "concierge: refusing to start — Remote Control name '%s' is already held outside this managed session:\n" "$SESSION" >&2
        while IFS= read -r _sp; do
            printf '  pid %s  %s\n' "$_sp" "$(ps -o tty=,lstart= -p "$_sp" 2>/dev/null)" >&2
        done <<<"$_stray"
        printf '  wakes sent by "%s wake" go to socket %s and never reach this pid.\n' "$0" "$SOCKET" >&2
        printf '  inspect it, then either kill it and retry, or attach to it directly.\n' >&2
        exit 4
    fi
    # CONVERGENCE CHECK BEFORE BRIEF. A live process holding the recorded session id means
    # the concierge is already up (possibly on a different socket, or outside tmux entirely —
    # see the tty check below). Starting a second claude on the same session causes a 4090
    # eviction race. Exit 0 — it is running, no second is needed. Find by the transcript the
    # holder has open, never argv (see concierge_live_pid).
    RESUME_ID="$(concierge_resume_id)"
    if [ -n "$RESUME_ID" ]; then
        _live="$(concierge_live_pid "$RESUME_ID")" && {
            # A HOLDER WITH A REAL TTY IS LIVE ELSEWHERE, NOT HEADLESS (sp-epe0m). A bare
            # `claude --resume` typed into an SSH terminal holds the session with no tmux
            # session on this socket at all — the same signature the HEADLESS case below has —
            # but it is a person mid-conversation, not an orphan. Killing it, which
            # CONCIERGE_RECOVER_HEADLESS does automatically from cockpit-ensure, would end a
            # live session out from under them. `?` is ps's own mark for a process with no
            # controlling terminal, which is what a client actually orphaned by its dead tmux
            # server looks like.
            _live_tty="$(ps -o tty= -p "$_live" 2>/dev/null | tr -d '[:space:]')"
            if [ -n "$_live_tty" ] && [ "$_live_tty" != '?' ]; then
                printf 'concierge: session %s is live elsewhere — pid %s on tty %s (%s)\n' \
                    "$RESUME_ID" "$_live" "$_live_tty" "$(ps -o lstart= -p "$_live" 2>/dev/null)" >&2
                printf '  refusing to start a second client onto the same session.\n' >&2
                printf '  attach there, or end that session, then retry.\n' >&2
                exit 4
            fi
            # has-session already failed above; a live holder with no tty is headless.
            printf 'concierge: session %s is held by pid %s but is HEADLESS — no tmux session on socket %s\n' \
                "$RESUME_ID" "$_live" "$SOCKET" >&2
            printf '  the claude client outlived its tmux server; it cannot be attached to.\n' >&2
            printf '  recover:  kill %s && %s start\n' "$_live" "$0" >&2
            # cockpit.sh sets this: the operator's one command performs the recovery above
            # rather than printing it. The conversation is resumed by id, so nothing is lost
            # but the turn in flight — and a headless one cannot be reached locally anyway.
            [ "${CONCIERGE_RECOVER_HEADLESS:-0}" = 1 ] || exit 3
            printf '  recovering: killing headless pid %s\n' "$_live" >&2
            kill "$_live" 2>/dev/null
            for _i in 1 2 3 4 5 6 7 8 9 10; do [ -d "/proc/$_live" ] || break; sleep 0.5; done
            [ -d "/proc/$_live" ] && { printf '  pid %s did not exit; not starting a second\n' "$_live" >&2; exit 3; }
        }
    fi
    command -v claude >/dev/null || { echo "concierge: claude not on PATH" >&2; exit 1; }
    # THE SERVER BELOW INHERITS THIS PROCESS'S ENVIRONMENT AND KEEPS IT FOR LIFE. Started from
    # inside another Claude session — which is exactly how it gets started — it would hand that
    # session's identity to the concierge, and a client that thinks it is a child session does
    # not write a transcript. Clear them before the fork; scrub an existing server for the case
    # where this socket is already up. See cockpit/tmux-env.sh.
    _tmuxenv="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd -P)/cockpit/tmux-env.sh"
    bash "$_tmuxenv" scrub -L "$SOCKET" 2>/dev/null
    unset $(bash "$_tmuxenv" names) 2>/dev/null || true
    BRIEF="$(compose_brief)" || exit 1
    # A resume runs the conversation under --model, so it must name the session's own.
    MODEL="$MODEL_FLAG"
    [ -z "$MODEL" ] && [ -n "$RESUME_ID" ] && MODEL="$(concierge_session_model "$RESUME_ID")"
    [ -n "$MODEL" ] || MODEL="$(persona_model "$RUNE")"
    brief_summary "$BRIEF" "$MODEL"
    SHIM_DIR="$(write_tmux_shim)" || exit 1

    # NO --allowedTools. For an interactive session under bypassed permissions that flag can
    # only SUBTRACT, and the persona's remit is unbounded — see concierge.rune, where the
    # absence is the declaration. Every other persona names its tools because dwarf.sh passes
    # them as an allow list that keeps a worker inside its job.
    #
    # LAUNCHER INSTEAD OF INLINE. The brief's text cannot survive two rounds of shell quoting
    # inside tmux's command string (see compose_brief above). printf '%q' writes it as a
    # bash-safe literal in the launcher, so the content reaches claude intact regardless of
    # what characters the statute book contains.
    #
    # SPIRA_CONCIERGE=1 IS EXPORTED SO THE SESSION HOOK CAN IDENTIFY THIS SESSION. The global
    # session hook fires for every Claude session on the box; only this one should update the
    # recorded session id. The hook reads the id from the hook payload rather than guessing
    # from the transcript directory, so a clear or compact inside the session updates the file.
    LAUNCHER="$SPIRA_RUN/concierge-launch.sh"
    # write_launcher [resume-id] [fresh-id] — the one place the launcher is composed, so the fresh retry
    # below cannot drift from the first launch in what it exports.
    write_launcher() {
        local tmp="$LAUNCHER.$$"
        {
            printf '#!/usr/bin/env bash\n'
            printf 'export SPIRA_CONCIERGE=1\n'
            printf 'export PATH=%q:$PATH\n' "$SHIM_DIR"
            printf 'export SPIRA_RUN=%q\n' "$SPIRA_RUN"
            printf 'export SPIRA_TOML=%q\n' "$SPIRA_TOML"
            printf 'bash %q free-scope\n' "$SPIRA_RELEASE/concierge.sh"
            printf 'exec systemd-run --user --scope --quiet --unit=%s -- claude' "$SCOPE_UNIT"
            printf ' --remote-control %q --dangerously-skip-permissions --settings %q ' "$SESSION" "$(session_settings)"
            [ -n "$MODEL" ] && printf -- '--model %q ' "$MODEL"
            [ -n "${1:-}" ] && printf -- '--resume %q ' "$1"
            [ -n "${2:-}" ] && printf -- '--session-id %q ' "$2"
            # --channels takes a list: another flag must follow it, or it takes the prompt too.
            printf -- '--channels plugin:spira-sub@spira '
            printf -- '--append-system-prompt %q' "$(cat "$BRIEF")"
            if [ -z "${1:-}" ] && [ -n "$OPENING_PROMPT" ]; then
                printf ' %q' "$OPENING_PROMPT"
            fi
            printf '\n'
        } > "$tmp" && chmod +x "$tmp" && mv -f "$tmp" "$LAUNCHER" || { rm -f "$tmp"; return 1; }
    }
    [ -n "$RESUME_ID" ] && [ -n "$OPENING_PROMPT" ] &&
        printf 'concierge: resuming %s — --opening-prompt-file ignored (used only if the session must start fresh)\n' "$RESUME_ID" >&2
    # THE SESSION THE CLIENT STARTS IS NAMED HERE, BEFORE IT STARTS: a fresh start is handed an
    # id of this launcher's choosing, a resume keeps the one already recorded. The hook never
    # writes the record, so a crashed client's SessionEnd not running changes nothing.
    FRESH_ID=""
    [ -n "$RESUME_ID" ] || FRESH_ID="$(cat /proc/sys/kernel/random/uuid)"
    write_launcher "$RESUME_ID" "$FRESH_ID"
    [ -z "$FRESH_ID" ] || concierge_record "$FRESH_ID" || { echo "concierge: cannot write the session record" >&2; exit 1; }
    # concierge.service is Type=oneshot/KillMode=control-group: when start exits, systemd
    # kills the whole cgroup — the tmux server with it. A transient unit gives the server
    # its own cgroup that outlives the oneshot. Same trap and fix as lib.sh (dwarf call).
    # --remain-after-exit keeps the unit active after tmux new-session daemonizes and exits,
    # preventing the KillMode cleanup until the server itself stops.
    # PATH and HOME are the minimum the launcher needs: PATH to find claude, HOME for config.
    # SPIRA_RELEASE rides with them (sp-31gtu): the Concierge is a launcher too — the gates,
    # dwarves and cockpit it starts build their PATH from it.
    # SPIRA_TOML rides with them too (sp-p35wed), so a window opened later on this tmux server
    # resolves config like the launcher's own pane does.
    #
    # remain-on-exit ON, chained onto the same tmux invocation rather than set afterwards —
    # a set-option issued after the fact races the client's own exit. Without it, a client
    # that exits fast destroys the pane and the session with it, and the "session not found 3s
    # later" this function observes cannot be told apart from "the id truly cannot be resumed
    # any more" — which is the defect this whole branch exists to fix (sp-aaew9).
    UNIT_ENV=(--setenv=SPIRA_RELEASE="$SPIRA_RELEASE" --setenv=SPIRA_TOML="$SPIRA_TOML" \
        --setenv=PATH="$PATH" --setenv=HOME="$HOME")
    # A unit started while the server was already up holds nothing, and --remain-after-exit
    # would keep it active; settle_tmux_units stops it and any earlier unit the server left.
    launch_tmux_unit() {
        LAUNCH_UNIT="$TMUX_UNIT_PREFIX-$(cat /proc/sys/kernel/random/uuid)"
        LAUNCH_PRIOR="$(cat "$TMUX_UNIT_FILE" 2>/dev/null)"
        LAUNCH_SERVER_WAS_UP=0
        $TM list-sessions >/dev/null 2>&1 && LAUNCH_SERVER_WAS_UP=1
        systemd-run --user --collect --quiet --remain-after-exit --unit="$LAUNCH_UNIT" "${UNIT_ENV[@]}" -- \
            tmux -L "$SOCKET" new-session -d -s "$SESSION" -c "$BRAIN" "$1" \
            ';' set-option -t "$SESSION" remain-on-exit on "${@:2}" 9>&-
    }
    settle_tmux_units() {
        local holder="" u
        if $TM list-sessions >/dev/null 2>&1; then
            if [ "$LAUNCH_SERVER_WAS_UP" = 1 ]; then holder="$LAUNCH_PRIOR"; else holder="$LAUNCH_UNIT"; fi
        fi
        for u in "$LAUNCH_UNIT" "$LAUNCH_PRIOR"; do
            [ -z "$u" ] || [ "$u" = "$holder" ] || systemctl --user stop "$u.service" 2>/dev/null
        done
        if [ -n "$holder" ]; then printf '%s\n' "$holder" > "$TMUX_UNIT_FILE"; else rm -f "$TMUX_UNIT_FILE"; fi
    }
    launch_tmux_unit "$LAUNCHER" \
        ';' set-hook -g pane-died "run-shell \"touch '$CLAUDE_EXITED'\""
    dead_pane_output() {
        printf 'concierge: output from the dead pane:\n' >&2
        $TM capture-pane -t "$SESSION" -p -S - | grep -v '^[[:space:]]*$' >&2 || true
    }
    sleep "$LAUNCH_SETTLE"
    settle_tmux_units
    _dead="$($TM list-panes -t "$SESSION" -F '#{pane_dead}' 2>/dev/null | head -1)"
    if $TM has-session -t "$SESSION" 2>/dev/null && [ "$_dead" != 1 ]; then
        echo "concierge: started as Remote Control session '$SESSION'"
        echo "  attach locally:  tmux -L $SOCKET attach -t $SESSION"
        echo "  on the phone:    Claude app -> Remote Control -> $SESSION"
    elif [ -n "$RESUME_ID" ] && [ -z "$(concierge_transcript_path "$RESUME_ID")" ]; then
        # THE ONLY CASE A FRESH SESSION IS THE RIGHT ANSWER: the transcript itself is gone, so
        # there is nothing left to resume. The id it replaces is kept as the record's `previous:`.
        printf 'concierge: --resume %s has no transcript any more — starting fresh\n' "$RESUME_ID" >&2
        # Regenerate rather than filter: the launcher is one line, so grep -v would delete it.
        FRESH_ID="$(cat /proc/sys/kernel/random/uuid)"
        write_launcher "" "$FRESH_ID"
        concierge_record "$FRESH_ID" || { echo "concierge: cannot write the session record" >&2; exit 1; }
        $TM kill-session -t "$SESSION" 2>/dev/null
        for _i in $(seq 50); do $TM list-sessions >/dev/null 2>&1 || break; sleep 0.1; done # waits-on: the tmux server exiting; cap 5s
        launch_tmux_unit "$LAUNCHER"
        sleep "$LAUNCH_SETTLE"
        settle_tmux_units
        _dead="$($TM list-panes -t "$SESSION" -F '#{pane_dead}' 2>/dev/null | head -1)"
        if $TM has-session -t "$SESSION" 2>/dev/null && [ "$_dead" != 1 ]; then
            printf 'concierge: started FRESH (the recorded session could not be resumed)\n'
            printf '  attach locally:  tmux -L %s attach -t %s\n' "$SOCKET" "$SESSION"
            exit 0
        fi
        echo "concierge: failed to stay up even without --resume — run it in the foreground:" >&2
        [ "$_dead" = 1 ] && dead_pane_output
        echo "  cd $BRAIN && claude --remote-control $SESSION" >&2
        exit 1
    elif [ -n "$RESUME_ID" ]; then
        # THE DEFECT THIS FIXES (sp-aaew9): the transcript is intact — the real conversation —
        # but the client exited anyway (another holder, a crash, an eviction). NEVER discard
        # the id in this case: fail loudly instead, with what caused it, so recovery is one
        # command rather than a silent switch to an empty session nobody notices for hours.
        printf 'concierge: --resume %s exited without starting, but its transcript is intact — refusing to discard it\n' "$RESUME_ID" >&2
        if [ "$_dead" = 1 ]; then
            dead_pane_output
        fi
        _tp="$(concierge_transcript_path "$RESUME_ID")"
        _holders="$(concierge_fd_holders "$_tp")"
        if [ -n "$_holders" ]; then
            printf 'concierge: the transcript is held open by:\n' >&2
            while IFS= read -r _hp; do
                printf '  pid %s  %s\n' "$_hp" "$(ps -o cmd= -p "$_hp" 2>/dev/null)" >&2
            done <<<"$_holders"
        else
            printf 'concierge: nothing currently has the transcript open.\n' >&2
        fi
        printf '  recover by hand:  cd %s && claude --resume %s\n' "$BRAIN" "$RESUME_ID" >&2
        exit 5
    else
        echo "concierge: failed to stay up — run it in the foreground to see why:" >&2
        [ "$_dead" = 1 ] && dead_pane_output
        echo "  cd $BRAIN && claude --remote-control $SESSION" >&2
        exit 1
    fi
    ;;

attach)  exec $TM attach -t "$SESSION" ;;

wake)
    [ -n "${2:-}" ] || { echo "usage: concierge.sh wake \"<text>\"" >&2; exit 2; }
    $TM has-session -t "$SESSION" 2>/dev/null || { echo "concierge: not running" >&2; exit 1; }
    # FAIL LOUDLY RATHER THAN TYPE INTO A SESSION NOBODY IS READING (sp-rig42). has-session
    # only proves the tmux session exists; the pane inside it can hold a dead client — the
    # process exited and tmux left the pane open — and send-keys into a dead pane exits 0
    # having delivered nothing. #{pane_dead} is tmux's own liveness bit for the pane process.
    _wdead="$($TM list-panes -t "$SESSION" -F '#{pane_dead}' 2>/dev/null | head -1)"
    if [ "$_wdead" = "1" ]; then
        printf 'concierge: refusing to wake — the session exists but its pane process has exited\n' >&2
        printf '  tmux -L %s attach -t %s   # see what is left, then: %s start\n' "$SOCKET" "$SESSION" "$0" >&2
        exit 1
    fi
    # NEVER TYPE INTO A NON-EMPTY INPUT LINE: a wake mid-keystroke lands inside the operator's
    # half-written message. A wake is ONE try — it delivers or refuses at once, and the caller
    # retries on its own timer. Serialised by a lock so two callers never interleave keystrokes.
    # declare -F lets a caller `export -f` its own seams to control the look and the delivery.
    _wake_seamed=0
    if declare -F _wake_input_busy >/dev/null && declare -F _wake_cursor >/dev/null; then _wake_seamed=1; fi
    # One tmux call per look: the pane, then its cursor as the last line.
    _wake_look() {
        local l
        _look_busy=0; _look_cursor=""
        if [ "$_wake_seamed" = 1 ]; then
            _look_cursor="$(_wake_cursor)"
            _wake_input_busy && _look_busy=1 || _look_busy=0
            return 0
        fi
        _look_found=0
        while IFS= read -r l; do
            _look_cursor="$l"
            if [[ $_look_found = 0 && $l == ❯* ]]; then
                _look_found=1
                l="${l#❯}"; l="${l#"${l%%[![:space:]]*}"}"
                [ -z "$l" ] || _look_busy=1
            fi
        done < <($TM capture-pane -p -t "$SESSION" \; display-message -p -t "$SESSION" '#{cursor_x}.#{cursor_y}' 2>/dev/null)
    }
    declare -F _wake_deliver >/dev/null || _wake_deliver() {
        # -l sends the text literally; Enter is a separate key so a prompt mid-turn is queued, not split.
        $TM send-keys -t "$SESSION" -l -- "$1" && $TM send-keys -t "$SESSION" Enter
    }
    mkdir -p "$SPIRA_RUN" 2>/dev/null
    exec 8>"$SPIRA_RUN/concierge-wake.lock"
    flock 8
    _wake_look; _wake_prev="$_look_cursor"
    # waits-on: the pane's cursor — one settle between two looks shows whether it moved
    sleep "${CONCIERGE_WAKE_SETTLE_SECS:-1}"
    _wake_look
    if [ "$_look_busy" = 1 ] || [ -z "$_look_cursor" ] || [ "$_look_cursor" != "$_wake_prev" ]; then
        printf 'concierge: wake not delivered — the input line of %s holds text or is moving\n' "$SESSION" >&2
        exit 75
    fi
    _wake_deliver "$2"
    ;;

# CONVERGENCE ENTRY POINT. `here` is how the operator and the cockpit session pane join the
# one concierge process. It starts the concierge if it is not running, then attaches. A
# second standalone foreground claude is the defect, not a mode.
here)
    if $TM has-session -t "$SESSION" 2>/dev/null; then
        exec $TM attach -t "$SESSION"
    fi
    bash "$0" start || exit 1
    exec $TM attach -t "$SESSION"
    ;;

# RENDER IT AND PRINT THE PATH, CHANGING NOTHING. The brief is the part of this session that
# is easy to get wrong and impossible to see from outside once it has started, so it has a
# seam of its own: `brief` is what the suite drives and what the operator reads before
# deciding the persona says what he meant.
brief)
    [ $# -gt 1 ] && {
        printf 'concierge: brief takes no arguments\n' >&2
        printf '  to use the overlay without cd: claude ... --append-system-prompt-file "$(concierge.sh brief)"\n' >&2
        exit 2
    }
    b="$(compose_brief)" || exit 1; echo "$b"; ;;

status)
    if $TM has-session -t "$SESSION" 2>/dev/null; then
        if [ "$($TM list-panes -t "$SESSION" -F '#{pane_dead}' 2>/dev/null | head -1)" = 1 ]; then
            echo "concierge: pane dead  (restart with: $0 start)"
            $TM capture-pane -p -t "$SESSION" 2>/dev/null | grep -v '^$' | tail -5 | sed 's/^/    /'
            exit 1
        fi
        echo "concierge: running"
        $TM list-panes -t "$SESSION" -F '  pane #{pane_id} pid=#{pane_pid} #{pane_current_command}'
        echo "  last 15 lines:"
        $TM capture-pane -p -t "$SESSION" 2>/dev/null | grep -v '^$' | tail -15 | sed 's/^/    /'
    else
        echo "concierge: not running  (start with: $0 start)"
        exit 1
    fi
    ;;

stop)    $TM kill-session -t "$SESSION" 2>/dev/null && echo "concierge: stopped" ;;

_resume-id)      concierge_resume_id ;;      # internal: used by test suite
_live-pid)       concierge_live_pid "${2:-}" ;;      # internal: used by test suite
_session-model)  concierge_session_model "${2:-}" ;; # internal: used by test suite
_settings)       session_settings ;;  # internal: used by test suite
_stray-holders)  concierge_stray_holders ;;  # internal: used by test suite and doctor.sh
_write-tmux-shim) write_tmux_shim ;;         # internal: used by test suite

free-scope) free_session_scope ;;  # internal: the launcher runs it before it starts claude

# THE OPERATOR NAMES THE CONCIERGE'S SESSION BY HAND. Refused from inside any Claude client: the
# ancestry is read by pid, never listed.
designate)
    id="${2:-}"
    [ -n "$id" ] && [ $# -eq 2 ] || { echo "usage: concierge.sh designate <session-id>" >&2; exit 2; }
    ancestor="$(concierge_claude_ancestor)"; arc=$?
    if [ "$arc" -ne 1 ]; then
        if [ "$arc" -eq 0 ]; then
            what="refusing to designate $id: ancestor pid ${ancestor%% *} runs ${ancestor#* }"
        else
            what="refusing to designate $id: the ancestry of this process cannot be read (stopped at pid $ancestor)"
        fi
        _derr="$(printf '%s\nA designation of %s was attempted from inside a Claude session.\n' "$what" "$id" | \
            timeout 5 mail send operator --from "Concierge designate <concierge@spira>" \
            --subject "concierge.sh designate $id refused" --kind alert 2>&1 >/dev/null)" || \
            what="$what; the alert to the operator could not be sent: $(printf '%s' "$_derr" | head -1)"
        printf 'concierge: %s\n  exit: run it from your own terminal, outside any Claude session\n' "$what" >&2
        exit 1
    fi
    if [ "$(sed -n '1p' "$SPIRA_RUN/concierge-session" 2>/dev/null)" = "$id" ]; then
        echo "concierge: $id is already recorded as the Concierge's session; nothing written"
        exit 0
    fi
    if [ -z "$(concierge_transcript_path "$id")" ]; then
        printf 'concierge: refusing to designate %s: it has no transcript under %s\n  exit: designate an id that exists, as `claude --resume` would find it\n' "$id" "$SPIRA_TOKEN_PROJECTS" >&2
        exit 1
    fi
    concierge_record "$id" || { echo "concierge: cannot write the session record" >&2; exit 1; }
    printf 'concierge: recorded %s\n' "$id"
    sed 's/^/  /' "$SPIRA_RUN/concierge-session"
    ;;

*)       sed -n '3,10p' "$0" | sed 's/^# \{0,1\}//'; exit 1 ;;
esac
