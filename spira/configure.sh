#!/usr/bin/env bash
# configure.sh — bootstrap ~/.config/spira/ for an operator who has just cloned.
#
# Asks only about keys whose derived default is a trap. Writes the rest as
# commented-out lines showing what conf.sh would derive, so the file teaches what
# is available without forcing the operator to read the full key list.
#
# WHAT "TRAP KEY" MEANS. A key whose derived default is plausibly wrong for a
# fresh clone. On this harness the traps are:
#
#   SPIRA_PROD         derives to a path that typically does not exist on a new
#                      machine; install.sh refuses to write units whose ExecStart
#                      target is absent, so an unset SPIRA_PROD stops installation.
#
#   SPIRA_MAX_DWARVES /  a guess about the operator's own cores and account limits.
#   SPIRA_MAX_LIVE_DWARVES   Default (4 / empty) is wrong for a single-core box or
#                      a constrained API account and right for a sixteen-core one.
#
#   SPIRA_LOOM_ADDR    Loopback by design; Loom has no authentication in front of
#                      it, so binding to 0.0.0.0 exposes it to the LAN without any
#                      credential check. The default is safe, but it is the kind of
#                      value operators change without realising the consequence.
#
#   SPIRA_DOLT_DATA    Dolt server data directory. install.sh creates it, writes
#                      dolt-server.yaml, and starts dolt-beads.service. install
#                      refuses it empty, so configure does too.
#
#   SPIRA_GATE_TARGET_CAP_MIB / SPIRA_METRICS_FLUSH_MINUTES
#                      No registered default, and their readers need a value, so
#                      only the operator can answer. Neither accepts an empty answer.
#
# USAGE
#   configure.sh [--out PATH] [--prod PATH] [--max-dwarves N]
#                [--max-live-dwarves N|""] [--loom-addr ADDR]
#                [--dolt-data PATH] [--gate-target-cap-mib N]
#                [--metrics-flush-minutes N]
#
# NON-INTERACTIVE — every prompt has an env-var path:
#   CONFIGURE_OUT             output file (default: ${XDG_CONFIG_HOME:-$HOME/.config}/spira/spira.toml)
#   CONFIGURE_PROD            SPIRA_PROD
#   CONFIGURE_MAX_DWARVES       SPIRA_MAX_DWARVES
#   CONFIGURE_MAX_LIVE_DWARVES  SPIRA_MAX_LIVE_DWARVES (empty string = the registered default)
#   CONFIGURE_LOOM_ADDR       SPIRA_LOOM_ADDR
#   CONFIGURE_DOLT_DATA       SPIRA_DOLT_DATA (empty is refused)
#   CONFIGURE_GATE_TARGET_CAP_MIB    SPIRA_GATE_TARGET_CAP_MIB (empty is refused)
#   CONFIGURE_METRICS_FLUSH_MINUTES  SPIRA_METRICS_FLUSH_MINUTES (empty is refused)
#
# An unset env var triggers an interactive prompt if stdin is a TTY, or falls
# through to the derived default with a notice if not. The last two keys have no
# derived default: without a TTY, configure refuses instead and writes nothing.
#
# WHAT IS WRITTEN
#   `spira-config init` writes the answers and every other key at its registered
#   default, because the resolver refuses a key the file does not declare. Further
#   inputs: CONFIGURE_INSTANCE, CONFIGURE_ID_PREFIX, CONFIGURE_HOME_REPO,
#   CONFIGURE_HOME_REPO_PATH, CONFIGURE_DB, CONFIGURE_RUN, CONFIGURE_RELEASES,
#   CONFIGURE_OPERATED (0 = nobody reads escalations: doctor warns rather than fails).
set -uo pipefail
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd -P)"
# spira-config reads the key registry of the release this script ships in.
export SPIRA_HOME="$HERE"

# configure runs before install puts the release's bin/ on PATH: find spira-config in this tree's own release.
if ! command -v spira-config >/dev/null 2>&1 && [ -x "$HERE/../bin/spira-config" ]; then
    PATH="$(cd "$HERE/../bin" && pwd -P):$PATH"
fi

# ---------------------------------------------------------------------------
# Argument parsing.  Every trap key tracks "was it given?" separately so that
# an empty string is distinguishable from "not provided yet".
# ---------------------------------------------------------------------------
_out="${CONFIGURE_OUT:-}"

# Trap-key "given" flags — set if the var was exported by the caller.
_prod_given=;      [ -n "${CONFIGURE_PROD+x}"            ] && _prod_given=1
_maxdwarves_given=;  [ -n "${CONFIGURE_MAX_DWARVES+x}"       ] && _maxdwarves_given=1
_maxlive_given=;   [ -n "${CONFIGURE_MAX_LIVE_DWARVES+x}"  ] && _maxlive_given=1
_loom_given=;      [ -n "${CONFIGURE_LOOM_ADDR+x}"       ] && _loom_given=1
_dolt_given=;      [ -n "${CONFIGURE_DOLT_DATA+x}"       ] && _dolt_given=1
_gatecap_given=;   [ -n "${CONFIGURE_GATE_TARGET_CAP_MIB+x}"   ] && _gatecap_given=1
_flush_given=;     [ -n "${CONFIGURE_METRICS_FLUSH_MINUTES+x}" ] && _flush_given=1

_prod="${CONFIGURE_PROD:-}"
_maxdwarves="${CONFIGURE_MAX_DWARVES:-}"
_maxlive="${CONFIGURE_MAX_LIVE_DWARVES:-}"
_loom="${CONFIGURE_LOOM_ADDR:-}"
_dolt="${CONFIGURE_DOLT_DATA:-}"
_gatecap="${CONFIGURE_GATE_TARGET_CAP_MIB:-}"
_flush="${CONFIGURE_METRICS_FLUSH_MINUTES:-}"

while [ $# -gt 0 ]; do
    case "$1" in
        --out)              _out="$2";      shift 2 ;;
        --prod)             _prod="$2";    _prod_given=1;     shift 2 ;;
        --max-dwarves)        _maxdwarves="$2"; _maxdwarves_given=1; shift 2 ;;
        --max-live-dwarves)   _maxlive="$2"; _maxlive_given=1;  shift 2 ;;
        --loom-addr)        _loom="$2";    _loom_given=1;     shift 2 ;;
        --dolt-data)        _dolt="$2";    _dolt_given=1;     shift 2 ;;
        --gate-target-cap-mib)   _gatecap="$2"; _gatecap_given=1; shift 2 ;;
        --metrics-flush-minutes) _flush="$2";   _flush_given=1;   shift 2 ;;
        *) printf 'configure: unknown argument: %s\n' "$1" >&2; exit 1 ;;
    esac
done

# Default output path.
if [ -z "$_out" ]; then
    _out="${XDG_CONFIG_HOME:-$HOME/.config}/spira/spira.toml"
fi
_data="${XDG_DATA_HOME:-$HOME/.local/share}/spira"

if [ -n "$_dolt_given" ] && [ -z "$_dolt" ]; then
    printf 'configure: ERROR: SPIRA_DOLT_DATA is empty — install refuses it; give --dolt-data the directory the dolt server serves, or leave it unset for %s\n' "$_data/dolt" >&2
    exit 1
fi

# ---------------------------------------------------------------------------
# Guard: never overwrite an existing config.
# ---------------------------------------------------------------------------
if [ -f "$_out" ]; then
    printf 'configure: config file already exists: %s\n' "$_out"
    printf 'configure: remove it first if you want to regenerate it\n'
    exit 1
fi

# ---------------------------------------------------------------------------
# Defaults for the keys asked about and the paths a fresh box must name. Every other
# key is left to `spira-config init`, which writes it at its registered default.
# ---------------------------------------------------------------------------
_releases="${CONFIGURE_RELEASES:-$_data/releases}"
declare -A _defaults=(
    [SPIRA_PROD]="$_releases/current"
    [SPIRA_MAX_DWARVES]=4
    [SPIRA_MAX_LIVE_DWARVES]=
    [SPIRA_LOOM_ADDR]=127.0.0.1:8788
    [SPIRA_DOLT_DATA]="$_data/dolt"
)
_def() { printf '%s' "${_defaults[$1]-}"; }

# ---------------------------------------------------------------------------
# Interactive prompts for any trap key not already provided.
# Prints the prompt to stderr; reads from stdin; falls back to the derived
# default when stdin is not a TTY (so CI never hangs).
# ---------------------------------------------------------------------------
_ask() {
    local label="$1" key="$2" default="$3"
    if [ -t 0 ] && [ -t 2 ]; then
        printf '\n%s\n  default (from conf.sh): %s\n  value: ' "$label" "$default" >&2
        local ans
        read -r ans
        [ -z "$ans" ] && ans="$default"
        printf '%s' "$ans"
    else
        printf 'configure: no TTY; %s using derived default: %s\n' "$key" "$default" >&2
        printf '%s' "$default"
    fi
}

# For a key with no default: prints the typed answer, and fails when there is none.
_ask_required() {
    local label="$1" key="$2" var="$3" flag="$4" ans=
    [ -t 0 ] && [ -t 2 ] || return 1
    printf '\n%s\n  no default (also %s or %s)\n  %s: ' "$label" "$var" "$flag" "$key" >&2
    read -r ans
    [ -n "$ans" ] && printf '%s' "$ans"
}

if [ -z "$_prod_given" ]; then
    _prod="$(_ask \
        "SPIRA_PROD — the activated release directory systemd executes from.
  The default resolves to SPIRA_RELEASES/current, the symlink release install-tarball
  swaps on each deployment. No release is activated on a fresh install;
  run release install-tarball before re-running spira-install." \
        SPIRA_PROD "$(_def SPIRA_PROD)")"
fi

if [ -z "$_maxdwarves_given" ]; then
    _maxdwarves="$(_ask \
        "SPIRA_MAX_DWARVES — maximum dwarves that may run at once (the task-pool ceiling).
  Four is the shipped default. Raise it on a many-core box; lower it on a
  single-core one or a constrained API account." \
        SPIRA_MAX_DWARVES "$(_def SPIRA_MAX_DWARVES)")"
fi

if [ -z "$_maxlive_given" ]; then
    _maxlive="$(_ask \
        "SPIRA_MAX_LIVE_DWARVES — whole-fleet ceiling (pool + lane runes combined).
  Empty takes the registered default. Set it when your API account
  limits how many parallel sessions you can run across ALL personas." \
        SPIRA_MAX_LIVE_DWARVES "$(_def SPIRA_MAX_LIVE_DWARVES)")"
fi

if [ -z "$_loom_given" ]; then
    _loom="$(_ask \
        "SPIRA_LOOM_ADDR — where Loom listens (host:port).
  Loopback (127.0.0.1:8788) is the safe default: Loom has no authentication,
  so 0.0.0.0 exposes your beads database to anyone on the LAN." \
        SPIRA_LOOM_ADDR "$(_def SPIRA_LOOM_ADDR)")"
fi

if [ -z "$_dolt_given" ]; then
    _dolt="$(_ask \
        "SPIRA_DOLT_DATA — the Dolt server's data directory.
  spira-install creates this directory, writes dolt-server.yaml, and starts
  dolt-beads.service to manage the server. Empty is refused." \
        SPIRA_DOLT_DATA "$(_def SPIRA_DOLT_DATA)")"
fi

if [ -z "$_gatecap_given" ]; then
    _gatecap="$(_ask_required \
        "SPIRA_GATE_TARGET_CAP_MIB — the MiB all gate build directories and the warm pool
  may hold together before idle trees and pooled entries are evicted. Size it as
  (gates at once + the warm pool's KEEP) times one gate build directory." \
        SPIRA_GATE_TARGET_CAP_MIB CONFIGURE_GATE_TARGET_CAP_MIB --gate-target-cap-mib)"
fi

if [ -z "$_flush_given" ]; then
    _flush="$(_ask_required \
        "SPIRA_METRICS_FLUSH_MINUTES — minutes the metrics and logs stores hold recent
  samples in memory before writing a small part to disk." \
        SPIRA_METRICS_FLUSH_MINUTES CONFIGURE_METRICS_FLUSH_MINUTES --metrics-flush-minutes)"
fi

_unanswered=0
_require() {
    [ -n "$1" ] && return
    printf 'configure: ERROR: %s has no value and no default — set %s or pass %s N\n' "$2" "$3" "$4" >&2
    _unanswered=1
}
_require "$_gatecap" SPIRA_GATE_TARGET_CAP_MIB CONFIGURE_GATE_TARGET_CAP_MIB --gate-target-cap-mib
_require "$_flush" SPIRA_METRICS_FLUSH_MINUTES CONFIGURE_METRICS_FLUSH_MINUTES --metrics-flush-minutes
[ "$_unanswered" -eq 0 ] || exit 1

# ---------------------------------------------------------------------------
# Write the config file through `spira-config init`: the answers below, and every other
# key at its registered default, so the resolver finds every key declared.
# ---------------------------------------------------------------------------
_repo_root="$(cd "$HERE/.." && pwd -P)"
_init_args=(
    --out "$_out"
    --instance "${CONFIGURE_INSTANCE:-prod}"
    --id_prefix "${CONFIGURE_ID_PREFIX:-sp}"
    --home_repo "${CONFIGURE_HOME_REPO:-$(basename "$_repo_root")}"
    --home_repo_path "${CONFIGURE_HOME_REPO_PATH:-$_repo_root}"
    --db "${CONFIGURE_DB:-$_data/db}"
    --run "${CONFIGURE_RUN:-$_data/run}"
    --releases "$_releases"
    --dolt_data "$_dolt"
    --prod "$_prod"
    --max_dwarves "${_maxdwarves:-4}"
    --loom_addr "${_loom:-127.0.0.1:8788}"
    --gate_target_cap_mib "$_gatecap"
    --metrics_flush_minutes "$_flush"
)
[ -n "$_maxlive" ] && _init_args+=(--max_live_dwarves "$_maxlive")
[ -n "${CONFIGURE_OPERATED:-}" ] && _init_args+=(--operated "$CONFIGURE_OPERATED")
mkdir -p "$(dirname "$_out")"
spira-config init "${_init_args[@]}" >/dev/null </dev/null \
    || { rm -f "$_out"; printf 'configure: ERROR: could not write %s\n' "$_out" >&2; exit 1; }

# Round-trip: the generated file must pass spira-config's own validation.
if ! _rt_warn="$(spira-config validate "$_out" 2>&1)"; then
    printf 'configure: ERROR: generated config is invalid:\n%s\n' "$_rt_warn" >&2
    rm -f "$_out"
    exit 1
fi

printf 'configure: wrote %s\n' "$_out"
printf 'configure: next steps:\n'
printf '  1. Edit %s (at minimum: update SPIRA_PROD)\n' "$_out"
printf '  2. Run: doctor\n'
