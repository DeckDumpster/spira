#!/usr/bin/env bash
#
# pre-activate.sh <release-dir> — five checks a release must pass before
# releases/current moves onto it. `release verify` runs this against the
# release it checks (a landing, skew refresh in release mode and rollback-local
# all verify before `release activate`), before the symlink flips. Exit 0 only if every check passes; on any failure, print each failed
# check to stderr and exit 1 — the caller leaves current where it was.
#
# Checks:
#   config     spira.toml, if one is in force on this host, validates against
#              THIS release's spira-config schema — not the host's
#   registry   every key a binary in the release reads (`check-config`) is registered in the
#              release's own spira/conf.d, so a binary is never promoted ahead of its keys
#   store      the bead store is reachable and has every column spira-lc reads and writes
#   units      every systemd unit renders with no unresolved placeholder
#   self-test  the release's own spira/self-test.sh
#
# Runtime dependencies are not checked here: `release verify` settles them from files alone.
set -uo pipefail

REL="${1:?usage: pre-activate.sh <release-dir>}"
[ -d "$REL" ] || { printf 'pre-activate: not a directory: %s\n' "$REL" >&2; exit 1; }

FAIL=0
fail() { printf 'pre-activate: FAIL %s: %s\n' "$1" "$2" >&2; FAIL=1; }
ok()   { printf 'pre-activate: ok   %s\n' "$1"; }

# A set SPIRA_TOML is the only config judged: whole spec, `:`-separated layers, none falls through.
toml_in_force() {
    local c
    [ -n "${SPIRA_TOML:-}" ] && { printf '%s' "$SPIRA_TOML"; return; }
    for c in "${SPIRA_REPO:-}/spira.toml" \
             "${XDG_CONFIG_HOME:-$HOME/.config}/spira/spira.toml" \
             /etc/spira/spira.toml; do
        [ -n "$c" ] && [ -f "$c" ] && { printf '%s' "$c"; return; }
    done
}

# Prints the first layer of the spec in SPIRA_TOML that is not a file, or the spec when it names none.
spec_unusable_layer() {
    local layer found=0 IFS=:
    [ -n "${SPIRA_TOML:-}" ] || return 0
    set -f
    for layer in $SPIRA_TOML; do
        [ -n "$layer" ] || continue
        found=1
        [ -f "$layer" ] || { set +f; printf '%s' "$layer"; return; }
    done
    set +f
    [ "$found" -eq 1 ] || printf '%s' "$SPIRA_TOML"
}

# --- config: spira.toml (if any is in force) validates against the release's schema ---
check_config() {
    local toml
    toml="$(toml_in_force)"
    local bad
    bad="$(spec_unusable_layer)"
    if [ -n "$bad" ]; then
        fail config "SPIRA_TOML=$toml: layer $bad is not a file"
        return
    fi
    if [ -z "$toml" ]; then
        ok "config (no spira.toml in force — nothing to validate)"
        return
    fi
    local bin="$REL/bin/spira-config"
    if [ ! -x "$bin" ]; then
        fail config "$bin not found in release"
        return
    fi
    local out rc
    out="$("$bin" validate "$toml" 2>&1)"
    rc=$?
    if [ "$rc" -ne 0 ]; then
        fail config "$toml: $out"
        return
    fi
    out="$(SPIRA_HOME="$REL/spira" SPIRA_REPO="${SPIRA_REPO:-$REL}" "$bin" resolve --sh-all --conf-d "$REL/spira/conf.d" "$toml" 2>&1 >/dev/null)"
    rc=$?
    if [ "$rc" -eq 0 ]; then
        ok config
    else
        fail config "$toml does not resolve under this release: $out"
    fi
}

# Sets unit_env to the AWS_*-free environment spira-runtime.service gives the service: every
# EnvironmentFile= of the unit this release installs, read as data. Fails the registry check
# when a file cannot be settled.
unit_environment() {
    local unit="$REL/systemd/spira-runtime.service" line f k v optional
    unit_env=()
    envfile="$unit"
    if [ ! -r "$unit" ]; then
        fail registry "cannot read $unit to learn spira-runtime's EnvironmentFile="
        return 1
    fi
    while IFS='=' read -r k _; do
        case "$k" in AWS_*) unit_env+=(-u "$k") ;; esac
    done < <(env)
    while IFS= read -r line; do
        case "$line" in EnvironmentFile=*) ;; *) continue ;; esac
        f="${line#EnvironmentFile=}"
        optional=0
        case "$f" in -*) optional=1; f="${f#-}" ;; esac
        f="${f//%h/$HOME}"
        envfile="$f"
        if [ ! -e "$f" ]; then
            [ "$optional" -eq 1 ] && continue
            fail registry "$unit names EnvironmentFile $f, which does not exist"
            return 1
        fi
        if [ ! -f "$f" ] || [ ! -r "$f" ]; then
            fail registry "spira-runtime's EnvironmentFile $f cannot be read"
            return 1
        fi
        while IFS= read -r line || [ -n "$line" ]; do
            case "$line" in ''|'#'*|';'*) continue ;; esac
            k="${line%%=*}"
            [ "$k" != "$line" ] || continue
            v="${line#*=}"
            case "$v" in
                \"*\") v="${v#\"}"; v="${v%\"}" ;;
                \'*\') v="${v#\'}"; v="${v%\'}" ;;
            esac
            unit_env+=("$k=$v")
        done < "$f"
    done < "$unit"
}

# --- registry: every key a binary reads is registered in the conf.d it will resolve against ---
check_registry() {
    local toml out rc failed_before="$FAIL"
    FAIL=0
    toml="$(toml_in_force)"
    local bad
    bad="$(spec_unusable_layer)"
    if [ -n "$bad" ]; then
        fail registry "SPIRA_TOML=$toml: layer $bad is not a file"
        FAIL=$((FAIL | failed_before))
        return
    fi
    if [ -z "$toml" ]; then
        FAIL="$failed_before"
        ok "registry (no spira.toml in force — nothing to resolve)"
        return
    fi
    if [ -x "$REL/bin/queue" ]; then
        out="$(SPIRA_RELEASE="$REL" SPIRA_TOML="$toml" "$REL/bin/queue" check-config 2>&1)"
        rc=$?
        [ "$rc" -eq 0 ] || fail registry "queue check-config refused: $out"
    fi
    if [ -x "$REL/bin/spira-runtime" ]; then
        local -a unit_env
        local envfile
        if unit_environment; then
            out="$(env ${unit_env[@]+"${unit_env[@]}"} SPIRA_RELEASE="$REL" SPIRA_TOML="$toml" "$REL/bin/spira-runtime" check-config 2>&1)"
            rc=$?
            if [ "$rc" -ne 0 ]; then
                fail registry "spira-runtime check-config refused (environment from the unit's EnvironmentFile $envfile): $out"
            fi
        fi
    fi
    if [ "$FAIL" -eq 0 ]; then
        ok registry
        FAIL="$failed_before"
    fi
}

# --- store: the bead store is reachable and has every column the release reads and writes ---
check_store() {
    if ! command -v spira-lc >/dev/null 2>&1; then
        fail store "spira-lc not on PATH"
        return
    fi
    local t="${SPIRA_STORE_CHECK_TIMEOUT:-30}" out rc attempt
    for attempt in 1 2; do
        out="$(timeout "$t" spira-lc admin-store check 2>&1)"
        rc=$?
        # 0 and 1 are the store's own answer.
        [ "$rc" -le 1 ] && break
    done
    if [ "$rc" -eq 0 ]; then
        ok store
    elif [ "$rc" -eq 1 ]; then
        fail store "schema mismatch: $out"
    elif [ "$rc" -eq 124 ]; then
        fail store "store slow: no answer in ${t} s (2 attempts)"
    else
        fail store "store slow/unreachable: $out"
    fi
}

# --- units: every systemd unit renders with no unresolved placeholder ---
check_units() {
    # sp-31dm0: units-install is a compiled binary in the release's bin/ now, not
    # systemd/install.sh.
    local inst="$REL/bin/units-install"
    if [ ! -x "$inst" ]; then
        fail units "$inst not found"
        return
    fi
    local out rc
    out="$(SPIRA_HOME="$REL/spira" SPIRA_REPO="$REL" "$inst" --render 2>&1)"
    rc=$?
    if [ "$rc" -ne 0 ]; then
        fail units "units-install --render exited $rc: $(printf '%s' "$out" | tail -5)"
        return
    fi
    local left
    left="$(printf '%s\n' "$out" | grep -oE '@[A-Z_]+@' | sort -u | tr '\n' ' ')"
    if [ -n "$left" ]; then
        fail units "unresolved placeholders: $left"
    else
        ok units
    fi
}

# --- self-test: the release's own smoke test ---
check_self_test() {
    local st="$REL/spira/self-test.sh"
    if [ ! -x "$st" ]; then
        fail self-test "$st not found"
        return
    fi
    local out rc
    out="$("$st" "$REL" 2>&1)"
    rc=$?
    if [ "$rc" -eq 0 ]; then
        ok self-test
    else
        fail self-test "$out"
    fi
}

check_config
check_registry
check_store
check_units
check_self_test

exit "$FAIL"
