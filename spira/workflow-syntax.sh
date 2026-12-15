#!/usr/bin/env bash
#
# workflow-syntax.sh — every workflow file under .github/workflows is judged by GitHub's own rules.
#
#   workflow-syntax.sh --gate <tree>   scan as a gate fence (prints `fence: ...`)
#
# A missing actionlint is a visible skip until a release lists it in spira/deps.toml, then a refusal.

# covers: spira/workflow-syntax.sh .github/workflows/*
set -uo pipefail

_ws_release_supplies() {
    local deps="${SPIRA_RELEASE:-}/spira/deps.toml"
    [ -n "${SPIRA_RELEASE:-}" ] && [ -f "$deps" ] && grep -q '^name = "actionlint"' "$deps"
}

cmd_gate() {
    local tree="${1:-.}" files=() f out rc=0
    cd "$tree" || { echo "workflow-syntax: no tree $tree" >&2; return 1; }
    for f in .github/workflows/*.yml .github/workflows/*.yaml; do
        [ -f "$f" ] && files+=("$f")
    done
    if [ "${#files[@]}" -eq 0 ]; then
        echo "workflow-syntax: no workflow file under $tree/.github/workflows; a scan that finds nothing proves nothing" >&2
        return 1
    fi
    if ! command -v actionlint >/dev/null 2>&1; then
        if _ws_release_supplies; then
            echo "workflow-syntax: actionlint is not on PATH and the active release supplies it; refusing" >&2
            return 1
        fi
        echo "workflow-syntax: actionlint is not in the active release; this check did not run"
        echo "fence: workflow-syntax checked ${#files[@]} workflow files (actionlint absent, not run)"
        return 0
    fi
    out="$(actionlint -no-color -shellcheck= -pyflakes= \
        -ignore 'potentially untrusted' -ignore 'label ".*" is unknown' "${files[@]}" 2>&1)" || rc=$?
    [ -z "$out" ] || printf '%s\n' "$out"
    [ "$rc" -eq 0 ] || return 1
    echo "fence: workflow-syntax checked ${#files[@]} workflow files"
}

if [ "${BASH_SOURCE[0]}" = "${0}" ]; then
    case "${1:-}" in
        --gate) shift; cmd_gate "${1:-.}"; exit $? ;;
        *) echo "usage: workflow-syntax.sh --gate <tree>" >&2; exit 2 ;;
    esac
fi
