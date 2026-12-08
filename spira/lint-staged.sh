#!/usr/bin/env bash
# usage: lint-staged.sh <spira-lint> [args...]
# Runs spira-lint under the tree's fixture config, as the round does, never under the caller's SPIRA_TOML.
# The round also layers its own host keys (repo paths); none of them is a lint rule's mode.
set -uo pipefail
tree="$PWD"
_t="$(SPIRA_TOML="$tree/spira/testlib/complete.toml" release config-stage "$tree")" || { echo 'lint-staged: cannot stage the tree config delta' >&2; exit 75; }
rc=0
SPIRA_TOML="$_t" "$@" || rc=$?
case "$_t" in */release-config-*/layer*) rm -rf "${_t%%/layer*}";; esac
exit "$rc"
