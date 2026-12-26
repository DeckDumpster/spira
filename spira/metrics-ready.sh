#!/usr/bin/env bash
#
# metrics-ready.sh — start each pinned metrics image as the tree's launcher runs it; fail when one never prints the text the launcher waits for.
#
#   metrics-ready.sh --base REF [--tree DIR] [--head REF] [--gate-bin PATH] [--timeout SECS] | --force
#
# Runs only when the diff base...head touches spira/metrics/stack.env, spira/metrics-stack.sh, spira/container-client.sh or this script; any
# other branch pays one git diff. Arguments and mounts are what the tree's launcher passes to the backend's client
# (captured through a stub), the text is the one it waits for, the image is stack.env's. Containers run on the
# backend SPIRA_CONTAINER_BACKEND names, unpublished and on no network, and are removed on every exit. Nothing is
# fetched: an image the store lacks, or a Grafana plugin the live unit installed at another version, prints
# `metrics-ready: could not run: <cause>` and exits 75, as does an unusable backend. A host with no installed plugin copy starts Grafana without the plugin and says so.
#
# Not covered: that the service works after its ready text, and the launcher's published ports.

# covers: spira/metrics-ready.sh spira/container-client.sh spira/metrics-stack.sh spira/metrics/stack.env
set -uo pipefail
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd -P)"

TREE="$PWD" BASE="" HEAD_REF=HEAD FORCE=0 LIMIT=120 GATE=()
while [ $# -gt 0 ]; do
    case "$1" in
        --tree) TREE="$2"; shift 2 ;;
        --base) BASE="$2"; shift 2 ;;
        --head) HEAD_REF="$2"; shift 2 ;;
        --gate-bin) GATE=("$2"); shift 2 ;;
        --timeout) LIMIT="$2"; shift 2 ;;
        --force) FORCE=1; shift ;;
        *) echo "metrics-ready: unknown argument: $1" >&2; exit 2 ;;
    esac
done
PARTS=(vm logs collector grafana)
INPUTS=(spira/metrics/stack.env spira/metrics-stack.sh spira/container-client.sh spira/metrics-ready.sh)

if [ "$FORCE" != 1 ]; then
    [ -n "$BASE" ] || { echo "metrics-ready: no base given (--base)" >&2; exit 2; }
    touched="$(git -C "$TREE" diff --name-only "$BASE...$HEAD_REF" -- "${INPUTS[@]}")" || exit 2
    if [ -z "$touched" ]; then
        echo "metrics-ready: skipped; the diff touches neither stack.env nor metrics-stack.sh, no container started"
        echo "fence: metrics-ready checked ${#PARTS[@]} services (0 touched, no container started)"
        exit 0
    fi
    echo "metrics-ready: inputs touched: $(echo $touched)"
fi

[ -f "$TREE/spira/metrics-stack.sh" ] || { echo "metrics-ready: the tree carries no spira/metrics-stack.sh" >&2; exit 2; }

work="$(mktemp -d)" || exit 2
run_id="spira-metrics-ready-$$"
CTR=()
cleanup() {
    local rc=$?
    [ "$rc" = 75 ] && [ "$FORCE" != 1 ] && ctr_report_inputs metrics-ready "${INPUTS[@]}"
    [ "${#CTR[@]}" -gt 0 ] && timeout 5 "${CTR[@]}" ps -a --filter "name=^$run_id-" --format '{{.Names}}' 2>/dev/null | while IFS= read -r c; do timeout 5 "${CTR[@]}" rm -f -v "$c" >/dev/null 2>&1; done
    rm -rf "$work"
}
trap cleanup EXIT
trap 'exit 130' INT TERM
. "$HERE/container-client.sh"
ctr_stage_config metrics-ready "$TREE" "$work" || exit 75
ctr_select metrics-ready "$work" || exit 75

mkdir "$work/stub" && cat > "$work/stub/podman" <<'STUB' && chmod +x "$work/stub/podman" && cp "$work/stub/podman" "$work/stub/docker" || exit 2
#!/bin/sh
while :; do case "$1" in -H|--*) shift 2 ;; *) break ;; esac; done
[ "$1" != info ] || echo name=rootless
[ "$1" != container ] || { echo 'No such container' >&2; exit 1; }
[ "$1" = run ] || exit 0
shift
printf '%s\0' "$@" > "$METRICS_READY_ARGS"
STUB
# The launcher's own `gate alert-routes` is stubbed; Grafana loads the tree's provisioning as the tree's gate assembles it, with the key's resolved value in the rules.
if [ ${#GATE[@]} = 0 ]; then
    # batch-job: compiles the tree's own gate, which a release older than this step lacks the subcommand of
    GATE=(timeout 600 cargo run -q --manifest-path "$TREE/Cargo.toml" -p gate --)
fi
"${GATE[@]}" alert-routes --provisioning "$TREE/spira/metrics/grafana/provisioning" --routes "$TREE/spira/metrics/alert-routes" --out "$work/provisioning" </dev/null || { echo "metrics-ready: the tree's provisioning does not assemble" >&2; exit 1; }
chmod -R a+rX "$work/provisioning"
printf '#!/bin/sh\nfor last; do :; done\nmkdir -p "$last"\n' > "$work/stub/gate" && chmod +x "$work/stub/gate" || exit 2

# Runs the launcher for one part against a client of the selected backend that records its `run` arguments instead of starting anything.
plan_of() {
    : > "$work/args"
    env -i PATH="$work/stub:$PATH" HOME="${HOME:-/}" XDG_RUNTIME_DIR="$work" SPIRA_METRICS_DATA="$work/data" SPIRA_RUN="$work/run" \
        SPIRA_METRICS_FLUSH_MINUTES=1 SPIRA_OTEL_KEEP_DAYS=1 SPIRA_METRICS_GRAFANA_ADDR=127.0.0.1:3000 SPIRA_METRICS_ALARM_ADDR=192.0.2.1:9433 \
        SPIRA_METRICS_ALERT_PATH_PING_URL=http://192.0.2.1:9 SPIRA_METRICS_CONCIERGE_READING_PING_URL=http://192.0.2.1:9 SPIRA_METRICS_ESCALATION_URL=http://192.0.2.1:9 \
        SPIRA_CONTAINER_BACKEND="$CTR_BACKEND" SPIRA_DOCKER_HOST="$CTR_ENDPOINT" \
        METRICS_READY_ARGS="$work/args" bash "$TREE/spira/metrics-stack.sh" "$1" >"$work/plan.out" 2>&1
    mapfile -d '' PLAN <"$work/args"
    PLAN=("${PLAN[@]//"$work/data/grafana-provisioning"/"$work/provisioning"}")   # the launcher stages the assembled tree; the plan mounts the one the tree's gate assembled above
    [ "${#PLAN[@]}" -gt 0 ] || { echo "metrics-ready: the launcher ran no container for $1:" >&2; cat "$work/plan.out" >&2; return 1; }
}

# Docker: the collector reads a 0644 copy of its config (the daemon's uid cannot open a private tree's file),
# and writable service data is container-managed tmpfs, so no container writes under $work.
docker_args() {
    local out=() v rest
    while [ $# -gt 0 ]; do
        if [ "$1" = -v ]; then
            v="$2" rest="${2#*:}"
            case "$rest" in
                /etc/otelcol/config.yaml:ro)
                    mkdir -m 700 "$work/config" && cp "${v%%:*}" "$work/config/collector.yaml" && chmod 644 "$work/config/collector.yaml" || return 1
                    v="$work/config/collector.yaml:$rest" ;;
                *:*) ;;
                /*) case "$v" in "$work"/data/*) out+=(--tmpfs "$rest"); shift 2; continue ;; esac; return 1 ;;
            esac
            out+=(-v "$v"); shift 2; continue
        fi
        case "$1" in --mount|--mount=*|--volume|--volume=*|-v?*) return 1 ;; esac
        out+=("$1"); shift
    done
    args=("${out[@]}")
}

failed=0 passed=0 unrunnable=0
for part in "${PARTS[@]}"; do
    plan_of "$part" || { failed=$((failed + 1)); continue; }
    args=() unit=""
    set -- "${PLAN[@]}"
    while [ $# -gt 0 ]; do
        case "$1" in
            --replace|--cgroups=split|--sdnotify=ignore) ;;
            --name) unit="$2"; shift ;;
            --network|-p) shift ;;
            -e) case "$2" in GF_INSTALL_PLUGINS=*) shift ;; *) args+=("$1") ;; esac ;;
            *) args+=("$1") ;;
        esac
        shift
    done
    case "$part" in vm) var=VM_IMAGE ;; logs) var=VL_IMAGE ;; collector) var=COLLECTOR_IMAGE ;; grafana) var=GRAFANA_IMAGE ;; esac
    image="$(. "$TREE/spira/metrics/stack.env" && printf '%s' "${!var}")"
    ready="$(grep -E "start_container $unit \"" "$TREE/spira/metrics-stack.sh" | head -n 1 | cut -d'"' -f2)"
    if [ -z "$unit" ] || [ -z "$image" ] || [ -z "$ready" ]; then
        echo "metrics-ready: $part: no container name, image or ready text found (name='$unit' image='$image' text='$ready')" >&2
        failed=$((failed + 1)); continue
    fi
    name="$run_id-$unit" log="$work/$unit.log"
    : > "$log"
    ctr_image_present metrics-ready "$image"; case $? in
        0) ;;
        1) unrunnable=$((unrunnable + 1))
           echo "metrics-ready: could not run: $CTR_BACKEND has no $image for $unit and the fence pulls nothing" >&2
           continue ;;
        *) unrunnable=$((unrunnable + 1)); continue ;;
    esac
    if [ "$part" = grafana ]; then
        plugins="$(. "$TREE/spira/metrics/stack.env" && ctr_grafana_plugin_dir metrics-ready "$VL_PLUGIN")" || { unrunnable=$((unrunnable + 1)); continue; }
        [ -z "$plugins" ] || args=(-v "$plugins:/var/lib/grafana/plugins:ro" "${args[@]}")
    fi
    if [ "$CTR_BACKEND" = docker ]; then
        rm -rf "$work/config"
        docker_args "${args[@]}" || { failed=$((failed + 1)); echo "metrics-ready: $unit: could not stage its Docker arguments" >&2; continue; }
    fi
    found=0
    # waits-on: the container's output, line by line; capped by $LIMIT through timeout on the attached podman
    while IFS= read -r line; do
        printf '%s\n' "$line" >> "$log"
        case "$line" in *"$ready"*) found=1; break ;; esac
    done < <(timeout "$LIMIT" "${CTR[@]}" run --name "$name" --network none --pull never "${args[@]}" 2>&1)  # batch-job: attached for the container's life
    timeout 5 "${CTR[@]}" rm -f -v "$name" >/dev/null 2>&1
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
[ "$unrunnable" = 0 ] || exit 75
echo "fence: metrics-ready checked $passed services"
