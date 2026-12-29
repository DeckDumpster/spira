#!/usr/bin/env bash
#
# doctor-check.sh — fail the image build when the flake's environments are not what PATH runs.
#
# Usage: doctor-check.sh [--root <dir>] <env-bin-dir>...
#
# Every program of each directory must be what its name runs. One the system runs setuid or
# through PAM stays the system's, and need only be there. --root stands in for / in the tests.
#
# covers: spira/testenv/Containerfile
set -uo pipefail

root=""
if [ "${1:-}" = --root ]; then root="${2:?--root needs a directory}"; shift 2; fi
[ $# -gt 0 ] || { echo "usage: doctor-check.sh [--root <dir>] <env-bin-dir>..." >&2; exit 2; }
fail=0

for dir in "$@"; do
    checked=0
    for prog in "$dir"/*; do
        [ -f "$prog" ] && [ -x "$prog" ] || continue
        name="${prog##*/}"
        checked=$((checked+1))
        found="$(type -P -- "$name")"
        if [ -z "$found" ]; then
            printf 'FAIL  %s — not on PATH\n' "$name"
        elif [ -u "$root/usr/bin/$name" ] || [ -e "$root/etc/pam.d/$name" ] || [ "$found" -ef "$prog" ]; then
            continue
        else
            printf 'FAIL  %s — PATH runs %s, not %s\n' "$name" "$found" "$prog"
        fi
        fail=$((fail+1))
    done
    printf 'doctor-check: %d programs of %s checked\n' "$checked" "$dir"
    if [ "$checked" -eq 0 ]; then
        printf 'FAIL  %s holds no program\n' "$dir"
        fail=$((fail+1))
    fi
done

if [ "$fail" -gt 0 ]; then
    printf 'doctor-check: image build FAILED — %d not complete\n' "$fail" >&2
    exit 1
fi
