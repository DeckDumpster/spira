#!/usr/bin/env bash
#
# metrics-ready.sh — start each pinned metrics image as the tree's launcher runs it; fail when one never prints the text the launcher waits for.
#
#   metrics-ready.sh --base REF [--tree DIR] [--head REF] [--timeout SECS] | --force
#
# Runs only when the diff base...head touches spira/metrics/stack.env or spira/metrics-stack.sh; any
# other branch pays one git diff. Text, image, arguments and mounts come from the launcher's own
# plan (SPIRA_METRICS_STACK_PLAN), so the check and the launcher cannot disagree. Containers run in
# the default podman store, unpublished and on no network, and are removed on every exit.
#
# Not covered: that the service works after its ready text, and the launcher's published ports.

# covers: spira/metrics-ready.sh spira/metrics-stack.sh spira/metrics/stack.env
set -uo pipefail

TREE="$PWD" BASE="" HEAD_REF=HEAD FORCE=0 LIMIT=120
while [ $# -gt 0 ]; do
    case "$1" in
        --tree) TREE="$2"; shift 2 ;;
        --base) BASE="$2"; shift 2 ;;
        --head) HEAD_REF="$2"; shift 2 ;;
        --timeout) LIMIT="$2"; shift 2 ;;
        --force) FORCE=1; shift ;;
        *) echo "metrics-ready: unknown argument: $1" >&2; exit 2 ;;
    esac
done
PARTS=(vm logs collector grafana)

if [ "$FORCE" != 1 ]; then
    [ -n "$BASE" ] || { echo "metrics-ready: no base given (--base)" >&2; exit 2; }
    touched="$(git -C "$TREE" diff --name-only "$BASE...$HEAD_REF" -- spira/metrics/stack.env spira/metrics-stack.sh)" || exit 2
    if [ -z "$touched" ]; then
        echo "metrics-ready: skipped; the diff touches neither stack.env nor metrics-stack.sh, no container started"
        echo "fence: metrics-ready checked ${#PARTS[@]} services (0 touched, no container started)"
        exit 0
    fi
    echo "metrics-ready: inputs touched: $(echo $touched)"
fi

command -v podman >/dev/null 2>&1 || { echo "metrics-ready: podman not found on PATH" >&2; exit 2; }
[ -f "$TREE/spira/metrics-stack.sh" ] || { echo "metrics-ready: the tree carries no spira/metrics-stack.sh" >&2; exit 2; }

work="$(mktemp -d)" || exit 2
run_id="spira-metrics-ready-$$"
cleanup() {
    timeout 20 podman ps -a --filter "name=^$run_id-" --format '{{.Names}}' 2>/dev/null | while IFS= read -r c; do timeout 10 podman rm -f -v "$c" >/dev/null 2>&1; done
    rm -rf "$work"
}
trap cleanup EXIT
trap 'exit 130' INT TERM

plan_of() {
    : > "$work/plan"
    env -i PATH="$PATH" HOME="${HOME:-/}" XDG_RUNTIME_DIR="$work" SPIRA_METRICS_DATA="$work/data" SPIRA_RUN="$work/run" \
        SPIRA_METRICS_FLUSH_MINUTES=1 SPIRA_OTEL_KEEP_DAYS=1 SPIRA_METRICS_GRAFANA_ADDR=127.0.0.1:3000 \
        SPIRA_METRICS_STACK_PLAN="$work/plan" bash "$TREE/spira/metrics-stack.sh" "$1" >"$work/plan.out" 2>&1 \
        || { echo "metrics-ready: the launcher gave no plan for $1:" >&2; cat "$work/plan.out" >&2; return 1; }
    mapfile -d '' PLAN <"$work/plan"
    [ "${#PLAN[@]}" -gt 2 ] || { echo "metrics-ready: the launcher's plan for $1 is empty" >&2; return 1; }
}

failed=0 passed=0
for part in "${PARTS[@]}"; do
    plan_of "$part" || { failed=$((failed + 1)); continue; }
    unit="${PLAN[0]}" ready="${PLAN[1]}"
    args=() image=""
    set -- "${PLAN[@]:2}"
    while [ $# -gt 0 ]; do
        case "$1" in
            --replace|--cgroups=split|--sdnotify=ignore) ;;
            --network|-p|--name) shift ;;
            *) args+=("$1") ;;
        esac
        shift
    done
    image="$(grep -o '^[A-Z]*_IMAGE=.*' "$TREE/spira/metrics/stack.env" | cut -d= -f2 | while IFS= read -r i; do for a in "${args[@]}"; do [ "$a" = "$i" ] && { echo "$i"; break 2; }; done; done)"
    [ -n "$image" ] || image="(not found in the plan's arguments)"
    name="$run_id-$unit" log="$work/$unit.log"
    : > "$log"
    found=0
    # waits-on: the container's output, line by line; capped by $LIMIT through timeout on the attached podman
    while IFS= read -r line; do
        printf '%s\n' "$line" >> "$log"
        case "$line" in *"$ready"*) found=1; break ;; esac
    done < <(timeout "$LIMIT" podman "${args[@]:0:1}" --name "$name" "${args[@]:1}" 2>&1)  # batch-job: attached for the container's life; pulls the pinned image when absent
    timeout 10 podman rm -f -v "$name" >/dev/null 2>&1
    if [ "$found" = 1 ]; then
        passed=$((passed + 1))
        echo "metrics-ready: $unit ($image) printed '$ready'"
    else
        failed=$((failed + 1))
        echo "metrics-ready: $unit ($image) never printed '$ready'; the container exited or ${LIMIT}s passed. Last lines:" >&2
        tail -n 20 "$log" >&2
    fi
done

[ "$failed" = 0 ] || { echo "metrics-ready: $failed of ${#PARTS[@]} services failed" >&2; exit 1; }
echo "fence: metrics-ready checked $passed services"
