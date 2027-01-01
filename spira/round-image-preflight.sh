#!/usr/bin/env bash
#
# round-image-preflight.sh — run the round image's setup in a throwaway base-OS container.
#
#   round-image-preflight.sh [--tree DIR] [--base REF] [--head REF] [--force] [--sysfs DIR]
#
# Runs only when the diff base...head touches a recipe input; every other branch pays one
# git diff. The plan is decided first, and only a setup-bound run stages and reads the config.
# A diff that only edits the apt-get install line of ami-setup.sh installs that line alone.
# Which check runs is decided by `round-vm preflight-plan`, from the same list the image hash
# is computed from. A red prints the failing setup line and the last 40 lines of output.
#
# The packages are installed once per base image content and install line, into an image of their
# own; the setup runs on that. The container work runs under SPIRA_PREFLIGHT_TIMEOUT and tells the
# gate so (`gate-own-clock`). `gate run-guard` removes the containers however this process ends.
# What still stays, `preflight_keep` removes, here and from gate-sweep.sh.
#
# Under SPIRA_PREFLIGHT_CACHE_ROOT it keeps cache/, tmp/ and, on podman, storage/ (graphroot) and run/
# (runroot, so layer-mount records never share a file with other containers'). All of it is held
# under SPIRA_PREFLIGHT_CACHE_BUDGET_GIB while no preflight runs. On docker the daemon
# keeps its own storage, and that directory too must not be on a rotational disk.
# An unusable backend (SPIRA_CONTAINER_BACKEND) is exit 75, never a fall to the other one.

# covers: spira/round-image-preflight.sh spira/container-client.sh spira/round-image-preflight-guest.sh round-vm/ami-setup.sh round-vm/src/template.sh round-vm/src/recipe.rs rust-toolchain.toml flake.nix flake.lock spira/testenv/Containerfile
set -uo pipefail

TREE="$PWD" BASE="${SPIRA_GATE_BASE:-}" HEAD_REF="${SPIRA_GATE_SELECT_HEAD:-${SPIRA_GATE_BRANCH:-HEAD}}" FORCE=0 SYSFS=/sys
while [ $# -gt 0 ]; do
    case "$1" in
        --tree) TREE="$2"; shift 2 ;;
        --base) BASE="$2"; shift 2 ;;
        --head) HEAD_REF="$2"; shift 2 ;;
        --force) FORCE=1; shift ;;
        --sysfs) SYSFS="$2"; shift 2 ;;
        *) echo "round-image-preflight: unknown argument: $1" >&2; exit 2 ;;
    esac
done
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd -P)"
log="" list="" stage="" inputs="" cname="" ROOT="" running="" CTR=() CTR_RM=()
cleanup() {
    local rc=$?
    [ "$rc" = 75 ] && [ "$FORCE" != 1 ] && [ -n "$inputs" ] && declare -F ctr_report_inputs >/dev/null && ctr_report_inputs round-image-preflight $inputs spira/round-image-preflight.sh
    local c
    # A slow disk's removals and waits are bounded here, not by the gate's deadline.
    [ -z "$running" ] || echo "gate-own-clock begin"
    # The guard and the next sweep take whatever this is cut off from removing.
    if [ -n "$cname" ]; then
        CTR_RM_SECS=600 ctr_remove "$cname" "$cname-pkgs"
        for c in "$cname" "$cname-pkgs"; do rm -f "/tmp/$c.cid"; done
    fi
    if [ -n "$running" ]; then
        rm -f "$running"
        CTR_RM_SECS=600 preflight_keep "$ROOT" "$SPIRA_PREFLIGHT_CACHE_BUDGET_GIB" "$guard_log" 600
        echo "gate-own-clock end"
    fi
    rm -rf ${stage:+"$stage"}; rm -f ${list:+"$list"}
}
trap cleanup EXIT
trap 'exit 130' INT TERM
IMAGE="${SPIRA_PREFLIGHT_BASE_IMAGE:-docker.io/library/ubuntu:26.04}"
LIMIT=""
. "$HERE/container-client.sh"
stage_config() {   # the tree's config, staged once; sets LIMIT from its SPIRA_PREFLIGHT_TIMEOUT
    [ -z "$stage" ] || return 0
    stage="$(mktemp -d)" || exit 75
    local hint=""
    [ "$FORCE" = 1 ] || hint="; rebase onto $BASE and rerun"
    ctr_stage_config round-image-preflight "$HERE/.." "$stage" "$hint" || exit 75
    LIMIT="$SPIRA_PREFLIGHT_TIMEOUT"
}

plan="" npaths="" hit="" apt_line="" apt_same=0
if [ "$FORCE" = 1 ]; then
    plan_args=(--force)
else
    [ -n "$BASE" ] || { echo "round-image-preflight: no base given (--base or SPIRA_GATE_BASE)" >&2; exit 2; }
    plan_args=(--tree "$TREE" --base "$BASE" --head "$HEAD_REF")
fi
if round-vm preflight-plan --force >/dev/null 2>&1; then plan_cmd=(round-vm)
else stage_config; plan_cmd=(timeout "$LIMIT" cargo run --manifest-path "$TREE/Cargo.toml" -p round-vm --); fi
plan_out="$("${plan_cmd[@]}" preflight-plan "${plan_args[@]}")" || exit 2
while IFS='=' read -r k v; do
    case "$k" in plan) plan="$v" ;; npaths) npaths="$v" ;; touched) hit="$v" ;; inputs) inputs="$v" ;; apt_line) apt_line="$v" ;; apt_same) apt_same="$v" ;; esac
done <<<"$plan_out"
[ -n "$plan" ] && [ "${npaths:-0}" -gt 0 ] || { echo "round-image-preflight: round-vm preflight-plan gave no plan" >&2; exit 1; }
if [ "$plan" = skip ]; then
    echo "round-image-preflight: skipped; no recipe input in the diff"
    echo "fence: round-image-preflight checked $npaths recipe paths against the diff (0 touched, setup not run)"
    exit 0
fi
[ "$FORCE" = 1 ] || echo "round-image-preflight: recipe inputs touched: $hit"

# Below the skip exit: staging is refused on a tree the box's live config is ahead of.
# conf.sh resolves this tree's keys, and the box declares a new one only once activation applies the tree's delta.
# Staging gets a scratch of its own, so cleanup cannot remove layers the caller staged.
stage_config

_disk_leaves() {   # _disk_leaves <sysfs-device-dir> -> "<disk> <rotational>" per backing disk; 2 when one cannot be read
    local dir="$1" slave rc=0
    if [ -d "$dir/slaves" ] && [ -n "$(ls -A "$dir/slaves" 2>/dev/null)" ]; then
        for slave in "$dir"/slaves/*; do _disk_leaves "$(readlink -f "$slave")" || rc=2; done
        return "$rc"
    fi
    [ -f "$dir/partition" ] && dir="$(dirname "$dir")"
    [ -f "$dir/queue/rotational" ] || return 2
    echo "$(basename "$dir") $(cat "$dir/queue/rotational")"
}

rotational_device() {   # rotational_device <sysfs-root> <path>: prints each rotational disk under <path>'s filesystem and returns 0; 1 when none is; 2 when a disk cannot be resolved
    local majmin leaves rc=0
    majmin="$(findmnt -n -o MAJ:MIN -T "$2" 2>/dev/null | head -n 1 | tr -d ' ')"
    [ -n "$majmin" ] && [ -e "$1/dev/block/$majmin" ] || return 2
    leaves="$(_disk_leaves "$(readlink -f "$1/dev/block/$majmin")")" || rc=2
    [ "$rc" -eq 0 ] || return 2
    printf '%s\n' "$leaves" | awk '$2 == 1 { print $1; found = 1 } END { exit !found }'
}

ctr_select round-image-preflight "$stage" || exit 75

ROOT="$SPIRA_PREFLIGHT_CACHE_ROOT"
case "$ROOT" in
    /*) ;;
    *) echo "round-image-preflight: SPIRA_PREFLIGHT_CACHE_ROOT must be an absolute path on a build disk (got '${ROOT}')" >&2; exit 75 ;;
esac
mkdir -p "$ROOT" || exit 75
ROOT="$(realpath "$ROOT")"
storage="$(ctr_storage_dir round-image-preflight)" || exit 75
for what_path in "SPIRA_PREFLIGHT_CACHE_ROOT:$ROOT" ${storage:+"the $CTR_BACKEND daemon's storage:$storage"}; do
    what="${what_path%%:*}" path="${what_path#*:}"
    dev="$(rotational_device "$SYSFS" "$path")"; rot=$?
    case "$rot" in
        0) echo "round-image-preflight: $what resolves to $path on rotational disk $(echo $dev); name a path on a build disk" >&2; exit 75 ;;
        1) ;;
        *) echo "round-image-preflight: $what resolves to $path, whose disk cannot be read from ${SYSFS}; refusing" >&2; exit 75 ;;
    esac
done
guard_log="$SPIRA_RUN/run-guard.log"
mkdir -p "$SPIRA_RUN" 2>/dev/null && { : >>"$guard_log"; } 2>/dev/null || guard_log="$ROOT/run-guard.log"
# Marked as running before anything under the root is made or used: a trim removes what no marked run holds.
mkdir -p "$ROOT/running" "$ROOT/used" || exit 75
echo "gate-own-clock begin"
preflight_keep "$ROOT" "" "$guard_log" 600
( flock -w 1800 9 && : > "$ROOT/running/$$" ) 9>"$ROOT/keep.lock" \
    || { echo "round-image-preflight: could not run: $ROOT/keep.lock stayed taken" >&2; exit 75; }
running="$ROOT/running/$$"
echo "gate-own-clock end"
CACHE="$ROOT/cache"
mkdir -p "$CACHE/registry" "$CACHE/target" "$CACHE/toolchains" "$ROOT/tmp" || exit 75
[ "$CTR_BACKEND" != podman ] || mkdir -p "$ROOT/storage" "$ROOT/run" || exit 75
export TMPDIR="$ROOT/tmp"
list="$(mktemp)"
git -C "$TREE" ls-files -z --cached --others --exclude-standard \
    | while IFS= read -r -d '' f; do if [ -e "$TREE/$f" ] || [ -L "$TREE/$f" ]; then printf '%s\0' "$f"; fi; done > "$list" \
    || { echo "round-image-preflight: cannot list the tree's source files" >&2; exit 1; }
# No --tmpdir: a fresh libpod tmpdir runs refresh, which frees every lock in uid-wide SHM shared with running containers (sp-s2gurw).
[ "$CTR_BACKEND" != podman ] || CTR=(podman --root "$ROOT/storage" --runroot "$ROOT/run")
cname="spira-round-image-preflight-$$"
# The cidfiles are under /tmp, not TMPDIR.
rm -f "/tmp/$cname.cid" "/tmp/$cname-pkgs.cid"
mounts=(-v "$TREE:/src:ro" -v "$list:/tree.list:ro" -v "$HERE/round-image-preflight-guest.sh:/guest.sh:ro"
        -v "$CACHE/registry:/cache/registry" -v "$CACHE/target:/cache/target"
        -v "$CACHE/toolchains:/cache/toolchains")

pkg_only=0
[ "$plan" = package-list ] && pkg_only=1

[ "$pkg_only" = 1 ] || {
    toolchain="$(sed -n 's/^channel *= *"\(.*\)"/\1/p' "$TREE/rust-toolchain.toml")"
    [ -n "$toolchain" ] || { echo "round-image-preflight: no channel in rust-toolchain.toml" >&2; exit 1; }
}

# The trap above does not outlive a SIGKILL, and bash holds a SIGTERM back until the client returns.
# A release without the subcommand is served by the tree's own gate.
# batch-job: compiles the tree's gate
guard_exe="$(gate run-guard exe </dev/null 2>/dev/null)" \
    || guard_exe="$(timeout 600 cargo run --manifest-path "$TREE/Cargo.toml" -p gate -- run-guard exe </dev/null)"
[ -n "$guard_exe" ] && mkdir -p "$stage/guard" \
    || { echo "round-image-preflight: could not run: no gate binary can guard this run's containers" >&2; exit 75; }
exec {ready_fd}< <(exec "$guard_exe" run-guard watch "$stage/guard" "$$" "$guard_log" "$cname" "$cname" "${CTR_RM[*]}" "$LIMIT" -- "${CTR[@]}" </dev/null)
read -r -t 60 -u "$ready_fd" ready && [ "$ready" = ready ] \
    || { echo "round-image-preflight: could not run: the guard of this run's containers did not start" >&2; exit 75; }
exec {ready_fd}<&-
CTR_START=("$guard_exe" run-guard client "$stage/guard" "$LIMIT" "${#CTR[@]}" "${CTR[@]}")

# A run that starts its container keeps its log here; the run that writes a new one removes the
# older ones past KEEP_LOGS (the newest is always its own).
KEEP_LOGS=20
mkdir -p "$ROOT/logs" || exit 75
log="$ROOT/logs/preflight-$(date +%s%N)-$$.log"; : > "$log" || exit 75
ls -1t "$ROOT"/logs/preflight-*.log 2>/dev/null | grep -vxF "$log" | tail -n +"$KEEP_LOGS" | while IFS= read -r old; do rm -f "$old"; done
start=$SECONDS start_epoch=$(date +%s)
left() { local r=$((LIMIT - (SECONDS - start))); [ "$r" -ge 1 ] || r=1; echo "$r"; }
echo "gate-own-clock begin"

PKG_REPO=localhost/spira-preflight-pkgs KEEP_IMAGES=3
run_image="$IMAGE" rc=0 installing=0
if [ -n "$apt_line" ]; then
    base_id() { timeout 30 "${CTR[@]}" image inspect --format '{{.Id}}' "$IMAGE" 2>/dev/null; }
    base="$(base_id)" || { timeout "$(left)" "${CTR[@]}" pull "$IMAGE" >>"$log" 2>&1; base="$(base_id)"; }
    [ -n "$base" ] || { echo "round-image-preflight: could not run: $CTR_BACKEND has no base image $IMAGE and could not pull it" >&2; exit 75; }
    install="$(printf '%s\n' 'set -euo pipefail' 'export DEBIAN_FRONTEND=noninteractive' 'rm -f /etc/apt/apt.conf.d/docker-clean' 'apt-get update -qq' "$apt_line")"
    run_image="$PKG_REPO:$(printf '%s\n' "$base" "$install" | sha256sum | cut -c1-32)"
    ctr_image_present round-image-preflight "$run_image"
    case $? in
        0) echo "round-image-preflight: packages not installed again: $run_image has this install line on this base image" ;;
        1)
            installing=1
            printf '%s\n' "$install" \
                | timeout "$(left)" "${CTR_START[@]}" run --name "$cname-pkgs" --cidfile "/tmp/$cname-pkgs.cid" -i --network host "$base" \
                    bash -s >>"$log" 2>&1
            rc=$?
            if [ "$rc" = 0 ]; then
                timeout "$(left)" "${CTR[@]}" commit "$cname-pkgs" "$run_image" >>"$log" 2>&1; rc=$?
            fi
            if [ "$rc" = 0 ]; then
                installing=0
                timeout 30 "${CTR[@]}" images --format '{{.Repository}}:{{.Tag}}' "$PKG_REPO" 2>/dev/null \
                    | tail -n +$((KEEP_IMAGES + 1)) | while IFS= read -r old; do timeout 60 "${CTR[@]}" rmi "$old" >/dev/null 2>&1; done
            fi ;;
        *) exit 75 ;;
    esac
fi
apt_secs=$((SECONDS - start))
for used in "$IMAGE" "$run_image"; do : > "$ROOT/used/${used//[\/:]/_}"; done
[ "$pkg_only" = 1 ] || : > "$ROOT/used/cache"
if [ "$rc" = 0 ] && [ "$pkg_only" = 0 ]; then
    timeout "$(left)" "${CTR_START[@]}" run --name "$cname" --cidfile "/tmp/$cname.cid" --network host "${mounts[@]}" \
        -e "PREFLIGHT_INSTALLED=$apt_line" "$run_image" \
        bash /guest.sh "$toolchain" >>"$log" 2>&1
    rc=$?
fi
wall=$((SECONDS - start))
echo "gate-own-clock end"

# Stage seconds are offsets of the guest's marks from the start, clamped into [previous, wall] so
# the four stages add up to the wall; a mark that never came leaves its stage 0.
_mark() { sed -n "s/^@stage $1 \([0-9][0-9]*\)\$/\1/p" "$log" | head -n 1; }
_offset() {   # _offset <mark> <previous>
    local m o
    m="$(_mark "$1")"; o="$2"
    [ -z "$m" ] || o=$((m - start_epoch))
    [ "$o" -ge "$2" ] || o="$2"
    [ "$o" -le "$wall" ] || o="$wall"
    echo "$o"
}
[ "$apt_secs" -le "$wall" ] || apt_secs="$wall"
if [ "$pkg_only" = 1 ]; then apt_secs=0 c_begin=0 c_apt="$wall" c_tool="$wall"
else c_begin="$(_offset begin "$apt_secs")"; c_apt="$(_offset rustup "$c_begin")"; c_tool="$(_offset cargo "$c_apt")"; fi
stages="container-start=$((c_begin - apt_secs)) apt=$((c_apt - c_begin + apt_secs)) toolchain=$((c_tool - c_apt)) rest=$((wall - c_tool))"
echo "stage-seconds: $stages (wall ${wall}s)" >> "$log"
report_kept() {
    echo "round-image-preflight: stage seconds: $stages"
    echo "round-image-preflight: kept log: $log"
}

if [ "$rc" -ne 0 ]; then
    line="$(grep -E '^\++ ' "$log" | tail -n 1)"
    echo "round-image-preflight: RED rc=$rc after ${wall}s (image $IMAGE)" >&2
    report_kept >&2
    [ "$rc" -ne 124 ] || echo "round-image-preflight: killed at the ${LIMIT}s limit" >&2
    echo "round-image-preflight: failing setup line: ${line:-<none traced>}" >&2
    echo "round-image-preflight: last 40 lines:" >&2
    grep -v '^@stage ' "$log" | tail -n 40 | cut -c1-300 >&2
    if [ "$apt_same" = 1 ] && [ "$installing" = 1 ]; then
        echo "round-image-preflight: NO VERDICT — the package install failed before the tree was used, on an install line identical to ${BASE}'s; the preflight's environment, not the branch" >&2
        exit 75
    fi
    exit 1
fi
if [ "$pkg_only" = 1 ]; then
    echo "round-image-preflight: package list installs; wall ${wall}s"
    report_kept
    echo "fence: round-image-preflight checked $npaths recipe paths against the diff (1 touched, package list installed)"
    exit 0
fi
echo "round-image-preflight: setup exited 0; wall ${wall}s"
report_kept
echo "fence: round-image-preflight checked $npaths recipe paths against the diff ($(echo $hit | wc -w) touched, setup ran)"
