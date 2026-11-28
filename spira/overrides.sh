#!/usr/bin/env bash
#
# overrides.sh — operator overrides held against a production checkout, as a harness concept.
#
#   overrides.sh apply [repo]     (re)apply every declared override that still needs it,
#                                 retiring any whose bead has landed
#   overrides.sh list             one line per override: name, bead, state
#   overrides.sh doctor [repo]    problems doctor should surface (failed / stale-certified)
#
# WHAT THIS REPLACES. A hand edit to the production checkout — a brief paragraph, a config
# cap — used to be held by a user systemd timer running specs outside the harness, invisible
# to doctor and the cockpit, and reverted for up to a minute by every `skew refresh` before
# the timer caught up (sp-qdh0x). `refresh` now calls this script immediately after it resets
# the checkout, so there is no window where the reset brief is live.
#
# THE SPEC FORMAT, unchanged from the specs it replaces, so an operator's existing
# `*.override` files move over as-is. A spec is a shell file defining:
#
#   BEAD="sp-xxxx"        the bead that makes this edit permanent
#   needed() { ... }      $1 = repo path; exit 0 if the override is not currently in effect
#   apply()  { ... }      $1 = repo path; make the edit
#   on_landed() { ... }   optional, $1 = repo path; runs once when BEAD lands
#
# RETIREMENT. Once the repo's landing ref carries a commit titled `spira: land <BEAD>`, the override is done:
# on_landed runs (if declared), then the spec moves to retired/ so it is never applied again
# but stays on disk for history. A spec whose on_landed() fails is left in place and reported
# — the failure that motivated this file was exactly a failure nobody saw
# (sp-qdh0x notes: the timer's own PATH lacked `bd`, so a restore silently did nothing).
#
# THE PATH A HOOK CAN TRUST. A systemd timer's PATH is minimal, and a spec run without
# conf.sh's assembled PATH fails to find its tools silently. Sourcing lib.sh sources conf.sh,
# the one place PATH is assembled, so every spec runs with the PATH other harness scripts use.
set -uo pipefail
_OV_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd -P)"
. "$_OV_DIR/lib.sh"

_ov_state_dir() { printf '%s/.state' "$SPIRA_OVERRIDES"; }

# _ov_landed <repo> <bead> — is a commit titled "spira: land <bead>", optionally followed by
# " — <title>" (land_subject(), lib.sh), an ancestor of the repo's landing ref? Never the
# checkout's HEAD: landings advance the ref without moving the checkout.
_ov_landed() {
    local repo="$1" bead="$2" ref sha subj
    ref="$(spira_landref "$repo")" || return 1
    while IFS=$'\t' read -r sha subj; do
        case "$subj" in
            "spira: land $bead" | "spira: land $bead "*)
                git -C "$repo" merge-base --is-ancestor "$sha" "$ref" 2>/dev/null && return 0 ;;
        esac
    done < <(git -C "$repo" log "$ref" --format='%H%x09%s' -F --grep="spira: land $bead" 2>/dev/null)
    return 1
}

# _ov_known <bead> — 0 when the store knows the bead, or cannot be asked (an unreachable store
# must not stop a load-shedding override from being held); 1 only on a reachable store's "no".
_ov_known() {
    spira_db_reachable || return 0
    [ -n "$(spira_bead_status "$1")" ]
}

# _ov_load <spec> — source one spec with a clean slate. Resets BEAD and the three functions
# first so a spec that declares none of them cannot inherit the previous spec's.
_ov_load() {
    local spec="$1"
    unset -f needed apply on_landed 2>/dev/null
    BEAD=""
    # shellcheck disable=SC1090
    . "$spec"
}

# _ov_report <text> — one chatter report on watch/overrides/event. A failure is said, never the
# pass's.
_ov_report() {
    python3 -c 'import json, sys, time
print(json.dumps({"level": "P2", "text": sys.argv[1], "at": int(time.time())}))' "$1" \
        | spira-pub --as overrides --topic watch/overrides/event --class chatter >/dev/null \
        || echo "overrides: watch/overrides/event not published: $1" >&2
}

apply_all() {
    local repo="${1:-$SPIRA_REPO}" dir="$SPIRA_OVERRIDES" state_dir spec name failed=0 found=0
    [ -d "$dir" ] || { echo "overrides: none declared (no directory at $dir)"; return 0; }
    state_dir="$(_ov_state_dir)"; mkdir -p "$state_dir" 2>/dev/null || true

    for spec in "$dir"/*.override; do
        [ -e "$spec" ] || continue
        found=1
        name="$(basename "$spec" .override)"
        if ! _ov_load "$spec"; then
            echo "overrides: $name: failed to load spec" >&2
            printf 'load-error\n' > "$state_dir/$name.failed"
            failed=$((failed+1))
            continue
        fi
        if [ -z "$BEAD" ]; then
            echo "overrides: $name: no BEAD declared — skipping" >&2
            continue
        fi
        if ! declare -f needed >/dev/null || ! declare -f apply >/dev/null; then
            echo "overrides: $name: missing needed() or apply() — skipping" >&2
            continue
        fi

        if _ov_landed "$repo" "$BEAD"; then
            local _ov_landed_rc=0
            if declare -f on_landed >/dev/null; then
                on_landed "$repo"; _ov_landed_rc=$?
            fi
            if [ "$_ov_landed_rc" != 0 ]; then
                echo "overrides: $name: on_landed failed for $BEAD (rc=$_ov_landed_rc) — leaving spec active" >&2
                printf 'on_landed-failed\n' > "$state_dir/$name.failed"
                failed=$((failed+1))
                continue
            fi
            if ! { mkdir -p "$dir/retired" && mv -f "$spec" "$dir/retired/$name.override"; }; then
                echo "overrides: $name: could not move the spec to retired/ — on_landed will run again" >&2
                printf 'retire-failed\n' > "$state_dir/$name.failed"
                failed=$((failed+1))
                continue
            fi
            rm -f "$state_dir/$name.failed"
            echo "overrides: $name: retired — $BEAD landed"
            local _ov_said="[overrides] $name retired: $BEAD landed; on_landed ran"
            "$_OV_DIR/inbox-append.sh" "$_ov_said" >/dev/null 2>&1 || true
            _ov_report "$_ov_said"
            continue
        fi

        if ! _ov_known "$BEAD"; then
            echo "overrides: $name: bead $BEAD is not in the store" >&2
            printf 'unknown-bead\n' > "$state_dir/$name.failed"
            failed=$((failed+1))
            continue
        fi

        if needed "$repo"; then
            if apply "$repo"; then
                rm -f "$state_dir/$name.failed"
                echo "overrides: $name: applied (awaiting $BEAD)"
            else
                echo "overrides: $name: apply failed for $BEAD" >&2
                printf 'apply-failed\n' > "$state_dir/$name.failed"
                failed=$((failed+1))
            fi
        fi
    done
    [ "$found" = 1 ] || echo "overrides: none declared in $dir"
    [ "$failed" -eq 0 ]
}

# list — name, bead, state (active|failed|retired). Read by the cockpit ops pane and doctor.
list_all() {
    local dir="$SPIRA_OVERRIDES" state_dir spec name state found=0
    [ -d "$dir" ] || { echo "overrides: none declared (no directory at $dir)"; return 0; }
    state_dir="$(_ov_state_dir)"

    for spec in "$dir"/*.override; do
        [ -e "$spec" ] || continue
        found=1
        name="$(basename "$spec" .override)"
        _ov_load "$spec" 2>/dev/null
        state=active
        [ -f "$state_dir/$name.failed" ] && state="failed:$(cat "$state_dir/$name.failed" 2>/dev/null)"
        printf '%s %s %s\n' "$name" "${BEAD:-?}" "$state"
    done
    for spec in "$dir"/retired/*.override; do
        [ -e "$spec" ] || continue
        found=1
        name="$(basename "$spec" .override)"
        _ov_load "$spec" 2>/dev/null
        printf '%s %s retired\n' "$name" "${BEAD:-?}"
    done
    [ "$found" = 1 ] || echo "overrides: none declared in $dir"
}

# doctor [repo] — problems doctor should surface: an override that failed to apply or
# retire, or whose bead has been CERTIFIED for over a day without landing (spec still active
# means refresh has not seen a `spira: land <BEAD>` commit yet — worth a human look, not a
# silent wait). One line per problem on stdout; exit 0 with none, 1 otherwise.
doctor_report() {
    local repo="${1:-$SPIRA_REPO}" dir="$SPIRA_OVERRIDES" state_dir spec name problems=0
    [ -d "$dir" ] || return 0
    state_dir="$(_ov_state_dir)"

    for spec in "$dir"/*.override; do
        [ -e "$spec" ] || continue
        name="$(basename "$spec" .override)"
        _ov_load "$spec" 2>/dev/null
        [ -n "$BEAD" ] || continue

        if [ -f "$state_dir/$name.failed" ]; then
            printf '%s: %s failed — %s\n' "$name" "$BEAD" "$(cat "$state_dir/$name.failed" 2>/dev/null)"
            problems=1
            continue
        fi

        if _ov_landed "$repo" "$BEAD"; then
            printf '%s: %s landed but the override is still active — apply has not run since\n' \
                "$name" "$BEAD"
            problems=1
            continue
        fi

        # Finished but undelivered, read from the lifecycle machine (sp-hyo5e) — never bd's
        # status, which is inert for a work bead (design §3.4): CERTIFIED for over a day and
        # still not landed means the delivery is stuck, and the override is outliving it.
        local _ov_cert_age
        _ov_cert_age="$(spira-lc show "$BEAD" 2>/dev/null | python3 -c '
import json, sys, time
try:
    b = (json.load(sys.stdin) or {}).get("bead") or {}
    if b.get("state") != "CERTIFIED" or b.get("since") in (None, ""):
        sys.exit(0)
    print(int(time.time()) - int(b["since"]))
except Exception:
    pass
' 2>/dev/null)"
        if [ -n "$_ov_cert_age" ] && [ "$_ov_cert_age" -gt 86400 ] 2>/dev/null; then
            printf '%s: %s certified %dh ago but not landed\n' "$name" "$BEAD" "$((_ov_cert_age/3600))"
            problems=1
        fi
    done
    [ "$problems" = 0 ]
}

case "${1:-list}" in
    apply)  shift; apply_all "$@" ;;
    list)   list_all ;;
    doctor) shift; doctor_report "$@" ;;
    *)      sed -n '3,8p' "$0" >&2; exit 2 ;;
esac
