#!/usr/bin/env bash
# plan-lint.sh — every suite declares its tier and UC coverage; every UC id
# it names exists in the typed catalogue; every T0-T3 UC has a cover; deleting
# a UC's last cover is refused. For --gaps and --orphans a cover is a Rust
# source's `// covers: UC-…` line (suite-coverage-json.sh); no suite header counts.
#
#   plan-lint.sh                    check every suite; exit 1 naming each violation
#   plan-lint.sh --check <file>     check one suite
#   plan-lint.sh --gaps             list T0-T3 UC ids with no covering suite or marker; exit 1 if any
#   plan-lint.sh --orphans <ref>    fail on a UC whose last cover was deleted since <ref>
#   plan-lint.sh --help             this text
#
# HARD FAILURES (exit 1)
#   - a suite (spira/test-*.sh) with no # tier: or no # covers: line
#   - a UC id token (UC-<area>-NN) on a suite's # covers: line that names no
#     use case in any docs/test-plan/*.toml catalogue
#   - a catalogue file itself: unknown field, bad tier, or an id declared
#     twice across any two catalogues (test-plan validate's own refusal)
#   - --orphans only: a UC whose last cover (at <ref>) is gone now,
#     with no [use_case.uncovered] marker and no new cover in this commit
#
#   - a launcher (a use case with a `launcher` table) whose site file is gone or no longer
#     contains its needle
#
#   - a UC declared at tier T0-T3 with no `// covers:` line naming it and no
#     [use_case.uncovered] marker (`gap:` lines; also --gaps' exit 1)
#
# REPORTED, NOT FAILED (--gaps)
#   - a launcher with no cover, marker or not (`launcher gap:` lines)
# See docs/test-plan/README.md for the schema and the tier table.
#
# THE CATALOGUE IS TYPED (docs/test-plan/*.toml, test-plan/src/lib.rs), so id
# existence and catalogue well-formedness are answered by the test-plan
# binary (invoked by name on the launcher's PATH, sp-gypjk), not
# by grepping markdown. Per-suite header presence stays a bash string check:
# it is about a suite file, not the catalogue.
#
# covers: spira/plan-lint.sh spira/suite-coverage-json.sh docs/test-plan/*.toml suite-select/
set -uo pipefail
HERE="$(cd "$(dirname "$0")" && pwd -P)"
ROOT="$(git -C "$HERE" rev-parse --show-toplevel 2>/dev/null)"
[ -n "$ROOT" ] || ROOT="$(cd "$HERE/.." && pwd -P)"
DOCS_DIR="$ROOT/docs/test-plan"

# catalogue_ucs -> "<uc-id> <tier>" one pair per line, from every docs/test-plan/*.toml
# catalogue via `test-plan catalogue-ids`. Returns 1 (having printed the real error) on a
# missing test-plan or a malformed catalogue — never silently empty, which would
# read every suite's UC id as unknown instead of naming the actual defect.
catalogue_ucs() {
    test-plan catalogue-ids --catalogue-dir "$DOCS_DIR"
}

# lint_one <file> <relpath> <catalogue-file> -> 0 clean, 1 violation (prints each to stdout)
lint_one() {
    local f="$1" rel="$2" cat="$3" tier cov uc bad=0
    tier="$(suite-select header tier "$f")"
    cov="$(suite-select header covers "$f")"
    if [ -z "$tier" ]; then
        printf '%s: missing # tier:\n' "$rel"
        bad=1
    fi
    if [ -z "$cov" ]; then
        printf '%s: missing # covers:\n' "$rel"
        bad=1
    fi
    for uc in $(suite-select header uc "$f"); do
        if ! grep -qxF "$uc" <(cut -d' ' -f1 "$cat" 2>/dev/null); then
            printf '%s: unknown UC id on # covers: %s\n' "$rel" "$uc"
            bad=1
        fi
    done
    return "$bad"
}

usage() {
    sed -n '2,30p' "$0" | sed 's/^# \{0,1\}//'
}

case "${1:-}" in
--help|-h)
    usage
    exit 0
    ;;
--check)
    [ -n "${2:-}" ] || { printf 'plan-lint: --check requires a file\n' >&2; exit 2; }
    _cat="$(mktemp)"; trap 'rm -f "$_cat"' EXIT
    catalogue_ucs > "$_cat" || exit 1
    lint_one "$2" "${2##*/}" "$_cat"
    exit $?
    ;;
--orphans)
    baseref="${2:?usage: plan-lint.sh --orphans <base-ref>}"
    _cur="$(mktemp)"; _prev="$(mktemp)"; trap 'rm -f "$_cur" "$_prev"' EXIT
    bash "$HERE/suite-coverage-json.sh" > "$_cur"
    bash "$HERE/suite-coverage-json.sh" --ref "$baseref" > "$_prev"
    test-plan orphans --catalogue-dir "$DOCS_DIR" --suites "$_cur" --prev-suites "$_prev"
    exit $?
    ;;
--gaps)
    _suites_json="$(mktemp)"; trap 'rm -f "$_suites_json"' EXIT
    bash "$HERE/suite-coverage-json.sh" > "$_suites_json" || exit 1
    _rc=0
    test-plan gaps --catalogue-dir "$DOCS_DIR" --suites "$_suites_json" || _rc=1
    test-plan launcher-gaps --catalogue-dir "$DOCS_DIR" --suites "$_suites_json" || _rc=1
    exit "$_rc"
    ;;
""|--lint)
    _cat="$(mktemp)"; trap 'rm -f "$_cat"' EXIT
    catalogue_ucs > "$_cat" || exit 1
    shopt -s nullglob
    suites=("$HERE"/test-*.sh)
    if [ "${#suites[@]}" -eq 0 ]; then
        printf 'plan-lint: no suites matched %s/test-*.sh — refusing to report clean\n' "$HERE" >&2
        exit 3
    fi
    bad=0
    test-plan launcher-sites --catalogue-dir "$DOCS_DIR" --root "$ROOT" >/dev/null || {
        test-plan launcher-sites --catalogue-dir "$DOCS_DIR" --root "$ROOT" 2>&1 >/dev/null
        bad=1
    }
    for f in "${suites[@]}"; do
        rel="${f#"$ROOT"/}"
        lint_one "$f" "$rel" "$_cat" || bad=1
    done
    _suites_json="$(mktemp)"
    if bash "$HERE/suite-coverage-json.sh" > "$_suites_json"; then
        test-plan gaps --catalogue-dir "$DOCS_DIR" --suites "$_suites_json" || bad=1
    else
        bad=1
    fi
    rm -f "$_suites_json"
    if [ "$bad" = 0 ]; then
        printf 'plan-lint: clean — all %d suite(s) declare # tier: and # covers:, every UC id known\n' \
            "${#suites[@]}"
        exit 0
    fi
    exit 1
    ;;
*)
    usage >&2
    exit 2
    ;;
esac
