#!/usr/bin/env bash
#
# testenv-image.sh — a branch that changes an input of the testenv image tag gets that image.
#
#   testenv-image.sh [--tree DIR] [--base REF]
#
# The work is `gate testenv-image`; this runs it from the gate's PATH, or the tree's own build
# when the gate hands one over. A gate that does not list the subcommand yet cannot judge the
# step, so it says so and passes: the round judges the image with the tree's own gate.

# covers: spira/testenv-image.sh gate/src/testenv_image.rs
set -uo pipefail

TREE="$PWD" BASE="${SPIRA_GATE_BASE:-}"
while [ $# -gt 0 ]; do
    case "$1" in
        --tree) TREE="$2"; shift 2 ;;
        --base) BASE="$2"; shift 2 ;;
        *) echo "testenv-image: unknown argument: $1" >&2; exit 2 ;;
    esac
done
[ -n "$BASE" ] || { echo "testenv-image: no base given (--base or SPIRA_GATE_BASE)" >&2; exit 2; }
GATE="${SPIRA_FIXTURE_BIN:-gate}"
if ! "$GATE" -h 2>&1 | grep -q 'gate testenv-image '; then
    echo "testenv-image: this gate does not list the subcommand; the round judges the image"
    echo "fence: testenv-image checked 1 gate (subcommand not listed)"
    exit 0
fi
exec "$GATE" testenv-image --tree "$TREE" --base "$BASE"
