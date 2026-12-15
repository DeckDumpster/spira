#!/usr/bin/env bash
#
# release-retract.sh — remove what a cut that failed while publishing made: a tag with no
# release, a draft with no tag, or both. A published release is never touched, and when the
# forge does not say whether the release is published nothing is deleted and the exit is
# non-zero. The draft goes before the tag, so no tag is left pointing at a release being removed.
#
# Usage: release-retract.sh <tag> [--repo <owner/repo>]
set -uo pipefail

_tag=""
_repo=()
while [ $# -gt 0 ]; do
    case "$1" in
        --repo)   _repo=(--repo "${2:-}"); shift 2 ;;
        --repo=*) _repo=(--repo "${1#--repo=}"); shift ;;
        -*)       printf 'release-retract: unknown option: %s\n' "$1" >&2; exit 2 ;;
        *)        _tag="$1"; shift ;;
    esac
done
[ -n "$_tag" ] || { printf 'usage: release-retract.sh <tag> [--repo <owner/repo>]\n' >&2; exit 2; }

_slug="${_repo[1]:-${GITHUB_REPOSITORY:-}}"
if [ -z "$_slug" ]; then
    printf 'release-retract: cannot retract %s: no --repo and no GITHUB_REPOSITORY\n' "$_tag" >&2
    exit 1
fi

_err="$(mktemp)"
trap 'rm -f "$_err"' EXIT
if _draft="$(timeout 5 gh release view "$_tag" --repo "$_slug" --json isDraft --jq .isDraft 2>"$_err")"; then
    case "$_draft" in
        false)
            printf 'release-retract: %s is published — leaving it and its tag\n' "$_tag"
            exit 0 ;;
        true) ;;
        *)
            printf 'release-retract: the forge gave no usable answer for %s (%s) — deleting nothing\n' "$_tag" "$_draft" >&2
            exit 1 ;;
    esac
    if ! _out="$(timeout 5 gh release delete "$_tag" --yes --repo "$_slug" 2>&1)"; then
        printf 'release-retract: could not delete draft release %s: %s\n' "$_tag" "$_out" >&2
        exit 1
    fi
elif grep -q 'release not found' "$_err"; then
    _draft=none
else
    printf 'release-retract: the forge did not say whether %s is published — deleting nothing: %s\n' \
        "$_tag" "$(cat "$_err")" >&2
    exit 1
fi

if ! _out="$(timeout 5 gh api --method DELETE "repos/$_slug/git/refs/tags/$_tag" 2>&1)"; then
    case "$_out" in
        *'Reference does not exist'*) ;;
        *)
            printf 'release-retract: could not delete tag %s: %s\n' "$_tag" "$_out" >&2
            exit 1 ;;
    esac
fi
printf 'release-retract: %s has no release and no tag (release was: %s)\n' "$_tag" "$_draft"
