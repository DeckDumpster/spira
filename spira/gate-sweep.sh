#!/usr/bin/env bash
#
# gate-sweep.sh — remove stale gate worktree registrations from a repository.
#
#   gate-sweep.sh <repo-path> [max-age-seconds]
#
# A gate worktree is stale when its path is under /tmp (the old default; $SPIRA_RUN is now
# preferred) OR when it is older than max-age-seconds and named .gate.<repo-basename>.
#
# Safe to run while gate.sh is running: the gate holds the worktree's lockfile, and the
# sweep skips any worktree whose lock it cannot immediately take — meaning an active gate
# is never interrupted.
#
# Called automatically from gate.sh before the flock, and safe to invoke by hand to clean
# up worktrees accumulated before gate.sh grew its own cleanup trap.
#
# ONLY TARGETS .gate.<repo-basename> WORKTREES. Other registrations — dwarf worktrees, the
# main checkout, session scratchpads — are left alone. Non-gate orphans accumulated before
# this script existed must be removed by hand.

# covers: spira/gate.sh spira/gate-sweep.sh
set -uo pipefail
. "$(dirname "$0")/lib.sh"

REPO="${1:?usage: gate-sweep.sh <repo-path> [max-age-seconds]}"
MAX_AGE="${2:-${SPIRA_GATE_SWEEP_AGE:-3600}}"
REPO_BASE="$(basename "$REPO")"
TARGET_NAME=".gate.${REPO_BASE}"
removed=0

while IFS= read -r wt_path; do
    [ "$wt_path" = "$REPO" ] && continue
    # Match both old-style .gate.<repo> and new per-branch .gate.<repo>.<key>.
    case "$(basename "$wt_path")" in
        "${TARGET_NAME}"|"${TARGET_NAME}".*) ;;
        *) continue ;;
    esac

    # SKIP IF THE LOCK IS HELD — a running gate has exclusive access to its tree. The lock
    # file lives at <tree>.lock; flock -n -x acquires exclusively without waiting. If the
    # gate holds it, this exits non-zero and we move on. If the lock can be taken, the gate
    # is not running on this tree and removal is safe.
    lockfile="${wt_path}.lock"
    if [ -e "$lockfile" ] && ! flock -n -x "$lockfile" sh -c ":" 2>/dev/null; then
        printf 'gate-sweep: skipping %s — gate lock is held\n' "$wt_path" >&2
        continue
    fi

    stale=0
    # Old-style location: under /tmp but NOT inside the configured runtime directory.
    # In production SPIRA_RUN lives under /workspaces; this guard stops tests from
    # treating their own gate tree as stale when SPIRA_RUN happens to be under /tmp.
    case "$wt_path" in
        /tmp/*)
            case "$wt_path" in
                "${SPIRA_RUN}/"*) : ;;   # inside the runtime dir — not old-style
                *) stale=1 ;;
            esac
            ;;
    esac
    if [ "$stale" -eq 0 ] && [ -d "$wt_path" ]; then
        mtime="$(stat -c %Y "$wt_path" 2>/dev/null || echo 0)"
        age=$(( $(date +%s) - mtime ))
        [ "$age" -gt "$MAX_AGE" ] && stale=1
    fi
    [ "$stale" -eq 0 ] && continue

    printf 'gate-sweep: removing stale worktree %s\n' "$wt_path" >&2
    git -C "$REPO" worktree remove --force "$wt_path" 2>/dev/null \
        || rm -rf "$wt_path" 2>/dev/null \
        || true
    removed=$(( removed + 1 ))
done < <(git -C "$REPO" worktree list --porcelain 2>/dev/null | awk '/^worktree /{print $2}')

[ "$removed" -gt 0 ] && printf 'gate-sweep: removed %d stale gate worktree(s)\n' "$removed" >&2

# BATCH HOME SWEEP — remove /tmp/spira-batch-* fixture homes orphaned by SIGKILL.
# A home is stale when its container is not among the running ones the selected container
# backend lists (`testenv container running`) AND its mtime exceeds the suite timeout.  A
# home that is too recent is skipped even if the container is gone — it may belong to a batch
# that just started and has not yet written its owner file (law-bound-the-rare-path).  A
# listing that fails proves no container absent, so no home is removed.
# SPIRA_PODMAN_PS_FILE: testing seam — a file whose lines are treated as running
# container names, replacing the live listing.
# SPIRA_BATCH_HOME_GLOB: testing seam — overrides the /tmp/spira-batch-* glob so a
# suite can sweep only its own fixtures without touching a live container's home.
_batch_timeout="${SPIRA_SUITE_TIMEOUT:-$MAX_AGE}"
_batch_glob="${SPIRA_BATCH_HOME_GLOB:-/tmp/spira-batch-*}"
_listing_failed=0
if [ -n "${SPIRA_PODMAN_PS_FILE:-}" ] && [ -f "${SPIRA_PODMAN_PS_FILE}" ]; then
    _live_containers="$(cat "${SPIRA_PODMAN_PS_FILE}" 2>/dev/null || true)"
elif ! _live_containers="$(timeout 5 testenv container running 2>/dev/null)"; then
    _listing_failed=1
    printf 'gate-sweep: the container backend did not list its running containers; removing no batch home\n' >&2
fi
for _bh in $_batch_glob; do
    [ "$_listing_failed" -eq 0 ] || break
    case "$_bh" in *.owner) continue ;; esac
    [ -e "$_bh" ] || continue
    _bh_name="$(basename "$_bh")"
    case "
${_live_containers}
" in
        *"
${_bh_name}
"*) continue ;;
    esac
    _bh_mtime="$(stat -c %Y "$_bh" 2>/dev/null || echo 0)"
    _bh_age=$(( $(date +%s) - _bh_mtime ))
    [ "$_bh_age" -le "$_batch_timeout" ] && continue
    printf 'gate-sweep: removing stale batch home %s (age %ds, container %s not running)\n' \
        "$_bh" "$_bh_age" "$_bh_name" >&2
    rm -rf "$_bh" 2>/dev/null || true
    removed=$((removed + 1))
done

# GRAFANA LOAD CONTAINERS — grafana-load.sh names its container spira-grafana-load-<pid of the
# step>, and its alert drills' spira-alert-drill-<pid>-<part>, on the selected backend. One whose step process is gone was
# orphaned by a SIGKILL; a live pid is another gate's. Sorted: a drill's Grafana goes before the store it shares a network with.
. "$(dirname "$0")/container-client.sh"
_gl_scratch="$(mktemp -d)" || exit 0
if ctr_select gate-sweep "$_gl_scratch"; then
    for _gl in $(for _gl_prefix in spira-grafana-load- spira-alert-drill-; do timeout 5 "${CTR[@]}" ps -a --filter "name=$_gl_prefix" --format '{{.Names}}' 2>/dev/null | sort; done); do
        _gl_pid="${_gl#spira-grafana-load-}"
        case "$_gl" in spira-alert-drill-*) _gl_pid="${_gl#spira-alert-drill-}"; _gl_pid="${_gl_pid%-*}" ;; esac
        case "$_gl_pid" in ''|*[!0-9]*) continue ;; esac
        kill -0 "$_gl_pid" 2>/dev/null && continue
        if _gl_out="$(timeout 5 "${CTR[@]}" "${CTR_RM[@]}" "$_gl" 2>&1)"; then
            printf 'gate-sweep: removed orphaned container %s\n' "$_gl" >&2
            removed=$((removed + 1))
        else
            printf 'gate-sweep: could not remove %s: %s\n' "$_gl" "${_gl_out:-no answer from $CTR_BACKEND}" >&2
        fi
    done
    # ROUND IMAGE PREFLIGHT CONTAINERS left by a run that is gone. Failures go to the guard's log:
    # the gate discards this script's output.
    [ ! -d "${SPIRA_PREFLIGHT_CACHE_ROOT:-}" ] \
        || CTR_RM_SECS=600 preflight_keep "$SPIRA_PREFLIGHT_CACHE_ROOT" "" "$SPIRA_RUN/run-guard.log" 0
fi
rm -rf "$_gl_scratch"

[ "$removed" -gt 0 ] && printf 'gate-sweep: removed %d stale entry/entries total\n' "$removed" >&2
exit 0
