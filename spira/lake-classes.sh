#!/usr/bin/env bash
#
# lake-classes.sh — sorts the session lake's sessions into classes and prints the classes and the
# three counts (classes seen, classes with a test, sessions in no class with a test). Reads the
# lake through lake-query.sh; writes only the recorded splits (SPIRA_LAKE_SPLITS_FILE).
#
# Runs on the Spira machine with the reader's stored key, never in a builder session.
# covers: spira/conf.sh spira/deps.toml
set -uo pipefail
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd -P)"
. "$HERE/conf.sh"

[ -n "${SPIRA_LAKE_READ_URL:-}" ] || { echo "lake-classes: SPIRA_LAKE_READ_URL is not set, so there is no lake to read" >&2; exit 1; }
exec dwarf lake-classes --query "$HERE/lake-query.sh" --lake "$SPIRA_LAKE_READ_URL" \
    --splits "$SPIRA_LAKE_SPLITS_FILE" --fakes "$SPIRA_HOME/sim" \
    ${SPIRA_LAKE_SPLIT_CMD:+--split-cmd "$SPIRA_LAKE_SPLIT_CMD"} "$@"
