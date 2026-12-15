#!/usr/bin/env bash
#
# release-trailer.sh — the lines release.yml appends after the notes.
#
#   release-trailer.sh <sha> <testenv-image> <testenv-digest>
set -eu
printf '\ncommit: %s\nutc: %s\ntestenv-image: %s\ntestenv-digest: %s\n' \
    "$1" "$(date -u +%Y%m%dT%H%M%SZ)" "$2" "$3"
