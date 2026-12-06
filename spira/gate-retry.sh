#!/usr/bin/env bash
# gate-retry.sh <results-root> <rev> — re-run a failed batch's red suites once, serially.
#
# Red twice fails the gate. Red then green fails it too and names each suite as red-green: no
# agent runs in CI to give such a suite a verdict, and with no verdict the result is the red.
# Both outputs stay in the artifacts. Exits 1 without retrying when the first batch
# recorded no red suite: a failure this cannot attribute to a suite is not a flake.
#
# GATE_RETRY_MAX_RETRY (default: 5): skip the serial re-run when more than this many suites
# are genuinely red (non-timeout), or when they exceed half of all recorded results — whichever
# fires first. Timed-out suites (rc=124) never count toward the structural threshold; they are
# always re-run with a longer cap (GATE_RETRY_RERUN_TIMEOUT, default 1200 s).
#
# GATE_RETRY_ARTIFACTS: when set, the re-run passes `--artifacts <dir>` so it tests the same
# prebuilt executables the first batch did, on a runner with no cargo (testenv DESIGN D8).
set -uo pipefail
HERE="$(cd "$(dirname "$0")" && pwd -P)"
BATCH="${GATE_RETRY_BATCH:-testenv}"
ROOT="${1:?usage: gate-retry.sh <results-root> <rev>}"
REV="${2:?usage: gate-retry.sh <results-root> <rev>}"
_art=()
[ -n "${GATE_RETRY_ARTIFACTS:-}" ] && _art=(--artifacts "$GATE_RETRY_ARTIFACTS")

red_in() {
    local f status out=""
    for f in "$1"/*/*.result; do
        [ -f "$f" ] || continue
        read -r status _ < "$f"
        case "$status" in red|timeout) out="$out $(basename "$f" .result)" ;; esac
    done
    printf '%s' "${out# }"
}

reds="$(red_in "$ROOT")"
if [ -z "$reds" ]; then
    printf 'gate-retry: no red suite recorded under %s — nothing to retry\n' "$ROOT" >&2
    exit 1
fi

_red_count=0
for _r in $reds; do _red_count=$((_red_count+1)); done
_total_count=0
_hard_red_count=0
_timeout_count=0
for _f in "$ROOT"/*/*.result; do
    [ -f "$_f" ] || continue
    _total_count=$((_total_count+1))
    read -r _s _ < "$_f"
    case "$_s" in
        red)     _hard_red_count=$((_hard_red_count+1)) ;;
        timeout) _timeout_count=$((_timeout_count+1)) ;;
    esac
done
: "${GATE_RETRY_MAX_RETRY:=5}"
_structural=0
[ "$_hard_red_count" -gt "$GATE_RETRY_MAX_RETRY" ] && _structural=1
[ "$_structural" -eq 0 ] && [ "$_total_count" -gt "$GATE_RETRY_MAX_RETRY" ] && \
    [ $((_hard_red_count * 2)) -gt "$_total_count" ] && _structural=1
if [ "$_structural" -eq 1 ]; then
    printf 'gate-retry: %d of %d suites red — structural, not flaky; serial re-run skipped\n' \
        "$_red_count" "$_total_count" >&2
    for _s in $reds; do printf '::error title=red suite::%s\n' "$_s"; done
    exit 1
fi

printf 'gate-retry: re-running serially: %s\n' "$reds"
rc=0
if [ "$_timeout_count" -gt 0 ]; then
    printf '%s\n' $reds | SPIRA_SUITE_TIMEOUT="${GATE_RETRY_RERUN_TIMEOUT:-1200}" \
        SPIRA_BATCH_RESULTS="$ROOT-retry" "$BATCH" ${_art[@]+"${_art[@]}"} --mode serial --suites - "$REV" || rc=$?
else
    printf '%s\n' $reds | SPIRA_BATCH_RESULTS="$ROOT-retry" "$BATCH" ${_art[@]+"${_art[@]}"} --mode serial --suites - "$REV" || rc=$?
fi
case "$rc" in
    0)  for s in $reds; do printf '::error title=red-green suite::%s was red on the batch, then green on the serial re-run\n' "$s"; done
        printf 'gate-retry: red-green, failing: %s\n' "$reds" >&2
        exit 1 ;;
    2|3) exit "$rc" ;;
    *)  _reds_retry="$(red_in "$ROOT-retry")"
        printf 'gate-retry: red twice: %s\n' "$_reds_retry" >&2
        for _s in $_reds_retry; do
            printf '::error title=red-twice suite::%s\n' "$_s"
        done
        exit 1 ;;
esac
