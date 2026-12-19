#!/usr/bin/env bash
# usage: lint-staged.sh <spira-lint> [args...]
# Runs spira-lint under the tree's fixture config, as the round does, never under the caller's SPIRA_TOML.
# An item labelled `upgrade` (deciders/watch-runtime LABEL) is judged with --upgrade-item; labels that cannot be read leave it judged as any.
# The round also layers its own host keys (repo paths); none of them is a lint rule's mode.
set -uo pipefail
tree="$PWD"
_t="$(SPIRA_TOML="$tree/spira/testlib/complete.toml" release config-stage "$tree")" || { echo 'lint-staged: cannot stage the tree config delta' >&2; exit 75; }
extra=()
bead=""
prev=""
for a in "$@"; do [ "$prev" != --gate-bead ] || bead="$a"; prev="$a"; done
if [ -n "$bead" ]; then
    case " $(timeout "${BD_TIMEOUT:-30}" spira-lc content show "$bead" --json 2>/dev/null | python3 -c '
import sys, json
try: d = json.load(sys.stdin)
except Exception: raise SystemExit
d = d if isinstance(d, list) else [d]
if d: print(" ".join(d[0].get("labels") or []))' 2>/dev/null) " in
        *" upgrade "*) "$1" --help 2>&1 | grep -q -- --upgrade-item && extra=(--upgrade-item) ;;
    esac
fi
rc=0
SPIRA_TOML="$_t" "$@" ${extra[@]+"${extra[@]}"} || rc=$?
case "$_t" in */release-config-*/layer*) rm -rf "${_t%%/layer*}";; esac
exit "$rc"
