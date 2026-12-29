#!/usr/bin/env bash
#
# workflow-syntax.sh — every workflow file under .github/workflows is judged by GitHub's own rules.
#
#   workflow-syntax.sh --gate <tree>   scan as a gate fence (prints `fence: ...`)

# covers: spira/workflow-syntax.sh .github/workflows/*
set -uo pipefail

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
        echo "workflow-syntax: actionlint is not on PATH; refusing" >&2
        return 1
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
