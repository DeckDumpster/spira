#!/usr/bin/env bash
# suite-coverage-json.sh — the tree's test coverage as JSON, for the test-plan binary to
# validate against the typed catalogue.
#
#   suite-coverage-json.sh                working tree
#   suite-coverage-json.sh --ref <ref>     as the tree stood at <ref>
#
# A Rust source line `// covers: UC-…` (a #[test] naming the use case it verifies) counts as
# cover: it is listed as a T0 entry under the source file's own path.
#
# tier: T0
# covers: spira/suite-coverage-json.sh
set -uo pipefail
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd -P)"
ROOT="$(git -C "$HERE" rev-parse --show-toplevel 2>/dev/null)"
[ -n "$ROOT" ] || ROOT="$(cd "$HERE/.." && pwd -P)"

json_escape() {
    local s="$1"
    s="${s//\\/\\\\}"
    s="${s//\"/\\\"}"
    printf '%s' "$s"
}

emit_rust() {
    local line file ids id first_id
    local -A seen=()
    while IFS= read -r line; do
        # A grep of a ref prefixes each line with `<ref>:`.
        [ -z "${1:-}" ] || line="${line#"$1:"}"
        file="${line%%:*}"
        ids="$(printf '%s' "${line#*:}" | grep -oE 'UC-[a-z0-9-]+-[0-9]+')"
        for id in $ids; do seen["$file"]="${seen[$file]:-} $id"; done
    done < <(git -C "$ROOT" grep -HE '^[[:space:]]*// covers: UC-' "$@" -- '*.rs' 2>/dev/null || true)
    for file in "${!seen[@]}"; do
        [ "$first" = 1 ] && first=0 || printf ','
        printf '{"path":"%s","tier":"T0","covers":[' "$(json_escape "$file")"
        first_id=1
        for id in $(printf '%s\n' ${seen[$file]} | sort -u); do
            [ "$first_id" = 1 ] && first_id=0 || printf ','
            printf '"%s"' "$id"
        done
        printf ']}'
    done
}

ref=""
case "${1:-}" in
    --ref) ref="${2:?usage: suite-coverage-json.sh --ref <ref>}" ;;
    "") ;;
    *) printf 'suite-coverage-json.sh: unknown argument %s\n' "$1" >&2; exit 2 ;;
esac

printf '['
first=1
if [ -n "$ref" ]; then
    emit_rust "$ref"
else
    emit_rust
fi
printf ']\n'
