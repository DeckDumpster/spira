#!/usr/bin/env bash
# acceptance-agent.sh — deterministic stub for acceptance CI.
# Set SPIRA_AGENT to this path. Replaces claude in dwarf.sh: drains stdin
# (the dwarf prompt), commits acceptance-probe-<bead-id>.txt, finishes the bead with
# `work submit` exactly as `work prime` tells a real model to, and
# prints its own saga, which the adapter passes through.
#
# IT RUNS IN THE MODEL'S RESTRICTED ENVIRONMENT AND MAY USE NOTHING A MODEL CANNOT. Under
# lifecycle enforcement that environment has no bd, no SPIRA_DB and no release bin/ — PATH
# holds model-bin/ (only `work`, sp-zf4q3) and every bead operation is a `work` verb
# (sp-st0mm). The stub used to source conf.sh (which printed "spira-config not found on
# PATH" and resolved nothing) and `bd close` via SPIRA_DB; it died on "SPIRA_DB: unbound
# variable", so the probe bead cycled READY -> WORKING -> READY and never SUBMITTED
# (local acceptance phases A and D, 2026-10-05).
set -uo pipefail

cat >/dev/null  # drain the dwarf prompt from stdin

told() { printf '{"told":"full","value":%s}' "$1"; }
untold='{"told":"not"}'
printf '{"at":%s000,"entry":"session_opened","version":1,"tool":"acceptance-agent","model":%s,"session":%s,"declares":{"asks_about":[],"refusal_carries_reason":false,"mid_session_messages":"none","resumes":false,"exit_codes":false}}\n' \
    "$(date +%s)" "$untold" "$untold"
turn_ended() {
    printf '{"at":%s000,"entry":"turn_ended","outcome":"done","why":"finished","label":%s,"detail":%s,"spent":{"duration_ms":%s,"api_ms_total":%s,"model_turns":%s,"input_tokens":%s,"cache_read_tokens":%s,"output_tokens":%s,"thinking_tokens":%s,"cost_usd_total":%s}}\n' \
        "$(date +%s)" "$(told '"success"')" "$untold" "$(told 100)" "$untold" "$(told 1)" \
        "$untold" "$untold" "$untold" "$untold" "$(told 0)"
}

# A SWEEP SESSION HAS NO BEAD. Sweep personas call the agent with no
# BEAD_ID; there is nothing to commit or close, so report a finished turn and succeed. Exiting
# 1 here left the unit FAILED and every later deploy's pre-health check refused on it.
if [ -z "${BEAD_ID:-}" ]; then
    turn_ended
    exit 0
fi

# dwarf.sh cd'd to the worktree before invoking us; PWD is the worktree.
# ONE FILE PER BEAD, WITH THE BEAD IN IT. A fixed empty acceptance-probe.txt was committed
# once, in phase A, and phase D's bead (same scratch repo, surviving state) then had nothing
# to commit — it closed on nothing and never landed.
printf '%s\n' "$BEAD_ID" > "acceptance-probe-${BEAD_ID}.txt"
git add "acceptance-probe-${BEAD_ID}.txt"
git commit -m "${BEAD_ID}: acceptance probe"

# The tip is read from this worktree's HEAD; the bead is the one `work` is bound to.
if ! work submit; then
    echo "acceptance-agent.sh: work submit failed for ${BEAD_ID}" >&2
    exit 1
fi

turn_ended
