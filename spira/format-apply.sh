#!/usr/bin/env bash
# format-apply.sh — applies the formatter a repository declares in .spira/format.toml.
#
#   format-apply.sh staged            the pre-commit hook: the staged files, in the index
#   format-apply.sh branch <base>     the submit row: the files HEAD changed against <base>
#
# The declared command runs in a scratch export of the tree being judged, so it reaches only
# the files it would format there (a fixture outside every module tree stays as it is), and
# only the files this commit or branch changed are taken back from it. A repository with no
# .spira/format.toml is left as it is.
set -uo pipefail

mode="${1:-}"
base="${2:-}"
case "$mode" in
staged) ;;
branch) [ -n "$base" ] || { echo "format-apply: branch needs a base ref" >&2; exit 2; } ;;
*) echo "usage: format-apply.sh staged | branch <base>" >&2; exit 2 ;;
esac

top="$(git rev-parse --show-toplevel)" || exit 1
cd "$top" || exit 1
G=(git --literal-pathspecs)

decl="$(git show HEAD:.spira/format.toml 2>/dev/null)" || decl=""
[ "$mode" = staged ] && { decl="$(git show :.spira/format.toml 2>/dev/null)" || decl=""; }
[ -n "$decl" ] || exit 0
run="$(sed -n 's/^run *= *"\(.*\)" *$/\1/p' <<<"$decl" | head -n1)"
glob="$(sed -n 's/^glob *= *"\(.*\)" *$/\1/p' <<<"$decl" | head -n1)"
[ -n "$run" ] && [ -n "$glob" ] || { echo "format-apply: .spira/format.toml needs run and glob" >&2; exit 1; }

changed=()
if [ "$mode" = staged ]; then
    while IFS= read -r -d '' f; do changed+=("$f"); done \
        < <(git diff --cached --name-only -z --diff-filter=AM -- ":(glob)$glob")
else
    while IFS= read -r -d '' f; do changed+=("$f"); done \
        < <(git diff --name-only -z --diff-filter=AM "$base...HEAD" -- ":(glob)$glob")
fi
[ "${#changed[@]}" -gt 0 ] || exit 0

scratch="$(mktemp -d "${TMPDIR:-/tmp}/spira-format.XXXXXX")" || exit 1
trap 'rm -rf "$scratch"' EXIT
if [ "$mode" = staged ]; then
    git checkout-index -a --prefix="$scratch/" || exit 1
else
    git archive HEAD | tar -x -C "$scratch" || exit 1
fi
(cd "$scratch" && bash -c "$run") >"$scratch.log" 2>&1
rc=$?
if [ "$rc" -eq 126 ] || [ "$rc" -eq 127 ]; then
    cat "$scratch.log" >&2
    echo "format-apply: the declared formatter ($run) cannot run; refusing" >&2
    rm -f "$scratch.log"; exit 1
fi
[ "$rc" -eq 0 ] || { echo "format-apply: the formatter reported errors; a file it could not format stays as it is:" >&2; sed 's/^/  /' "$scratch.log" >&2; }
rm -f "$scratch.log"

for f in "${changed[@]}"; do
    new="$scratch/$f"
    [ -f "$new" ] || continue
    if [ "$mode" = staged ]; then
        have="$("${G[@]}" rev-parse ":$f")" || continue
    else
        have="$("${G[@]}" rev-parse "HEAD:$f")" || continue
    fi
    want="$(git hash-object -w --path="$f" "$new")" || exit 1
    [ "$want" != "$have" ] || continue
    if [ "$mode" = staged ]; then
        entry_mode="$("${G[@]}" ls-files -s -- "$f" | cut -d' ' -f1 | head -n1)"
        "${G[@]}" update-index --cacheinfo "$entry_mode,$want,$f" || exit 1
        # Unstaged edits to the same file survive: the format's change is merged into them, and
        # a file the merge cannot take is left as it is.
        if git cat-file blob "$have" | cmp -s - "$top/$f"; then
            git cat-file blob "$want" >"$top/$f"
        else
            git cat-file blob "$have" >"$scratch.base"
            if git merge-file -p "$top/$f" "$scratch.base" "$new" >"$scratch.merged"; then
                cat "$scratch.merged" >"$top/$f"
            else
                echo "format-apply: $f has unstaged edits the format conflicts with; the index holds the formatted file and the working file is unchanged" >&2
            fi
            rm -f "$scratch.base" "$scratch.merged"
        fi
    else
        cat "$new" >"$top/$f"
    fi
    echo "format-apply: formatted $f"
done
exit 0
