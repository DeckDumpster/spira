#!/usr/bin/env bash
#
# release-notes.sh — generate a release body from the landed beads between two commits.
#
#   release-notes.sh --prev <ref> --this <ref> [--tag T] [--prev-tag P] [--repo <dir>] [--run-url U]
#                     [--compare-url U]
#
# Commit subjects of the form "<prefix>: land <bead> — <title>" are the changes; the paths
# each touched decide its area. Config keys, units and migrations are read from the diff.
# With --tag, the notes open with docs/upgrading.md's section for that version, as at --this.
# Output goes through a scrubber: paths under /home, the host name and every line of
# spira/inventory-deny never leave this script.
set -uo pipefail

# GitHub answers a longer release body with: HTTP 422 ... body is too long (maximum is 125000 characters)
GITHUB_RELEASE_BODY_MAX=125000
# The room release-trailer.sh's output needs after this script's, measured at the longest
# values it can carry: a 40-character sha, a 39-character owner and a digest.
RELEASE_TRAILER_ROOM="$(bash "$(dirname "${BASH_SOURCE[0]}")/release-trailer.sh" \
    "$(printf 'a%.0s' {1..40})" "ghcr.io/$(printf 'o%.0s' {1..39})/spira-testenv:$(printf 't%.0s' {1..64})" \
    "sha256:$(printf 'd%.0s' {1..64})" | wc -c)"

prev="" this="" tag="" prev_tag="" repo="." run_url="" compare_url=""
while [ $# -gt 0 ]; do
    case "$1" in
        --prev) prev="$2"; shift 2 ;;
        --this) this="$2"; shift 2 ;;
        --tag) tag="$2"; shift 2 ;;
        --prev-tag) prev_tag="$2"; shift 2 ;;
        --repo) repo="$2"; shift 2 ;;
        --run-url) run_url="$2"; shift 2 ;;
        --compare-url) compare_url="$2"; shift 2 ;;
        *) printf 'release-notes: unknown argument %s\n' "$1" >&2; exit 2 ;;
    esac
done
[ -n "$prev" ] && [ -n "$this" ] || { printf 'release-notes: --prev and --this are required\n' >&2; exit 2; }
g() { git -C "$repo" "$@"; }
g rev-parse --verify -q "$this^{commit}" >/dev/null || { printf 'release-notes: no commit %s\n' "$this" >&2; exit 1; }
g rev-parse --verify -q "$prev^{commit}" >/dev/null || { printf 'release-notes: no commit %s\n' "$prev" >&2; exit 1; }

AREAS=(
    "Queue and rounds|batcher queue landing-pass gate round sift sentinel refinery"
    "Lifecycle|lifecycle bead work spira-claim spira-submission"
    "Testenv and simulation|testenv sim testkit spira-world test-plan"
    "Cockpit and ops pane|cockpit watchd watchtower census"
    "Habits and personas|habits runes dwarf persona"
    "Install and release|release install .github build-tarball"
    "Docs|docs README AGENTS CLAUDE wiki"
)
area_of() {
    local best="Other" bestn=0 spec name words w n f
    for spec in "${AREAS[@]}"; do
        name="${spec%%|*}"; words="${spec#*|}"; n=0
        for f in "$@"; do
            for w in $words; do
                case "$f" in "$w"/*|*/"$w"/*|*/"$w"*|"$w"*) n=$((n + 1)); break ;; esac
            done
        done
        [ "$n" -gt "$bestn" ] && { best="$name"; bestn=$n; }
    done
    printf '%s' "$best"
}

scrub() {
    local host sed_args=(-E -e 's#/(home|root|Users)/[^[:space:])`"'"'"']*#<path>#g')
    for host in "$(hostname -s 2>/dev/null)" "$(hostname -f 2>/dev/null)" "$(hostname 2>/dev/null)"; do
        [ -n "$host" ] && sed_args+=(-e "s#$(printf '%s' "$host" | sed 's/[.[\*^$#]/\\&/g')#<host>#Ig")
    done
    local deny="$repo/spira/inventory-deny" pat
    if [ -f "$deny" ]; then
        while IFS= read -r pat; do
            case "$pat" in ''|'#'*) continue ;; esac
            sed_args+=(-e "s#${pat//#/\\#}#<redacted>#Ig")
        done < "$deny"
    fi
    sed "${sed_args[@]}"
}

generate() {
    local re='^[^:]+: land (sp-[a-z0-9]+(\.[0-9]+)?) — (.*)$'
    declare -A bucket
    local n=0 sha subj id title kind area files
    while IFS=$'\t' read -r sha subj; do
        [[ "$subj" =~ $re ]] || continue
        id="${BASH_REMATCH[1]}"; title="${BASH_REMATCH[3]}"
        mapfile -t files < <(g diff-tree --no-commit-id --name-only -r -m --first-parent "$sha" 2>/dev/null)
        area="$(area_of "${files[@]}")"
        kind=""
        [[ "${title,,}" =~ (^|[^a-z])(fix|fixes|fixed)([^a-z]|$) ]] && kind=" (fix)"
        bucket["$area"]+="- $id — $title$kind"$'\n'
        n=$((n + 1))
    done < <(g log --first-parent --format='%H%x09%s' "$prev..$this")

    local ver="${tag:-$(g rev-parse --short "$this")}"
    printf '# %s\n\n' "$ver"
    printf 'Commit %s, %s. %d change%s since %s.\n\n' "$(g rev-parse --short "$this")" \
        "$(g log -1 --format=%cs "$this")" "$n" "$([ "$n" = 1 ] || echo s)" \
        "${prev_tag:-$(g rev-parse --short "$prev")}"

    if [ -n "$tag" ]; then
        local asks
        asks="$(g show "$this:docs/upgrading.md" 2>/dev/null |
            awk -v head="## ${tag#spira-}" '/^## / { on = ($0 == head) } on')"
        printf '%s\n\n' "${asks:-This release asks nothing of an installation.}"
    fi

    printf '## What changed\n\n'
    if [ "$n" = 0 ]; then printf 'No landed beads in this range.\n\n'; fi
    local a
    for a in "Queue and rounds" "Lifecycle" "Testenv and simulation" "Cockpit and ops pane" \
             "Habits and personas" "Install and release" "Docs" "Other"; do
        [ -n "${bucket[$a]:-}" ] || continue
        printf '### %s\n\n%s\n' "$a" "${bucket[$a]}"
    done

    printf '## Upgrade notes\n\n'
    local line any
    section() {
        local label="$1" status="$2" pathspec="$3" strip="$4" out
        set -f; local specs; read -ra specs <<< "$pathspec"; set +f
        out="$(g diff --name-status --diff-filter="$status" "$prev" "$this" -- "${specs[@]}" | cut -f2- | sed "s#$strip##" | sort)"
        [ -n "$out" ] || return 0
        any=1
        printf '**%s**\n\n' "$label"
        while IFS= read -r line; do printf -- '- `%s`\n' "$line"; done <<< "$out"
        printf '\n'
    }
    any=""
    section "Config keys added" A "spira/conf.d" "spira/conf.d/"
    section "Config keys removed" D "spira/conf.d" "spira/conf.d/"
    section "Systemd units/timers added" A "systemd/*.service systemd/*.timer" "systemd/"
    section "Systemd units/timers removed" D "systemd/*.service systemd/*.timer" "systemd/"
    section "Schema migrations added" A "*/migrations/*.sql" "^"
    [ -n "$any" ] || printf 'No config key, unit or migration changes.\n\n'

    printf '## Verification\n\n'
    printf 'Landed through the batch rounds; commit range `%s..%s`.\n' \
        "$(g rev-parse --short "$prev")" "$(g rev-parse --short "$this")"
    if [ -n "$run_url" ]; then
        printf 'Acceptance run for this commit: %s\n' "$run_url"
    fi
}

cap() {
    LC_ALL=C awk -v max=$((GITHUB_RELEASE_BODY_MAX - RELEASE_TRAILER_ROOM)) -v url="$compare_url" '
        { line[NR] = $0; total += length($0) + 1 }
        END {
            if (total <= max) { for (i = 1; i <= NR; i++) print line[i]; exit }
            dropped[NR + 1] = 0
            for (i = NR; i >= 1; i--) dropped[i] = dropped[i + 1] + (substr(line[i], 1, 2) == "- ")
            used[0] = 0
            for (i = 1; i <= NR; i++) used[i] = used[i - 1] + length(line[i]) + 1
            for (k = NR; k >= 0; k--) {
                n = dropped[k + 1]
                note = n " more items left out" (url == "" ? "." : "; the full list is at " url)
                if (used[k] + 1 + length(note) + 1 <= max) break
            }
            while (k > 0 && line[k] == "") k--
            for (i = 1; i <= k; i++) print line[i]
            print ""
            print note
        }'
}

generate | scrub | cap
