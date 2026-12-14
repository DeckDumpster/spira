#!/usr/bin/env bash
#
# grafana-load.sh — start the pinned Grafana on the tree's provisioning and dashboards; fail on what it refuses.
#
#   grafana-load.sh --base REF [--tree DIR] [--head REF] [--gate-bin PATH] [--timeout SECS] | --force
#
# Runs only when the diff base...head touches spira/metrics/grafana/, spira/metrics/stack.env,
# spira/metrics-stack.sh, spira/container-client.sh or this script; any other branch pays one git diff. The image and plugin are the
# ones stack.env gives the live unit, and the mounts are the live unit's, read-only, in a
# throwaway container of the backend SPIRA_CONTAINER_BACKEND names (podman's default store, never the
# metrics store, or the rootless Docker daemon at SPIRA_DOCKER_HOST). The container has no network and no pull: the
# image is the host's, the plugin is the live unit's installed copy, or absent (said on stderr) where the host keeps none, as in a round. Grafana's verdict is
# read by `gate grafana-log` from the log as Grafana writes it: any level=error line from the
# provisioners fails, printed verbatim; it passes once provisioning finished and the server listens.
# A cause outside the tree (backend, image, plugin, Grafana not starting without a refusal) prints
# `grafana-load: could not run: <cause>` and exits 75, which the gate records as no verdict.
#
# Not covered: what Grafana checks only when a rule evaluates or a panel queries, against live
# data sources (a bad query, an unknown metric, a rule that errors on NoData), and anything
# that needs the production credential, the alarm receiver or the network the live unit joins.

# covers: spira/grafana-load.sh spira/container-client.sh spira/metrics/grafana/* spira/metrics/stack.env spira/metrics-stack.sh
set -uo pipefail
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd -P)"

TREE="$PWD" BASE="" HEAD_REF=HEAD FORCE=0 GATE=() LIMIT=300
while [ $# -gt 0 ]; do
    case "$1" in
        --tree) TREE="$2"; shift 2 ;;
        --base) BASE="$2"; shift 2 ;;
        --head) HEAD_REF="$2"; shift 2 ;;
        --gate-bin) GATE=("$2"); shift 2 ;;
        --timeout) LIMIT="$2"; shift 2 ;;
        --force) FORCE=1; shift ;;
        *) echo "grafana-load: unknown argument: $1" >&2; exit 2 ;;
    esac
done
if [ ${#GATE[@]} = 0 ]; then
    # batch-job: compiles the tree's own gate, which a release older than this step lacks the subcommand of
    # outlives the log follower's $LIMIT, so the limit is never reported as the reader failing
    GATE=(timeout "$((LIMIT + 30))" cargo run -q --manifest-path "$TREE/Cargo.toml" -p gate --)
fi
INPUTS=(spira/metrics/grafana/ spira/metrics/stack.env spira/metrics-stack.sh spira/container-client.sh spira/grafana-load.sh)
PROV="spira/metrics/grafana/provisioning" DASH="spira/metrics/grafana/dashboards"

n="$(find "$TREE/$PROV" "$TREE/$DASH" -type f 2>/dev/null | wc -l)"
[ "$n" -gt 0 ] || { echo "grafana-load: the tree carries no file under $PROV or $DASH" >&2; exit 1; }

if [ "$FORCE" != 1 ]; then
    [ -n "$BASE" ] || { echo "grafana-load: no base given (--base)" >&2; exit 2; }
    touched="$(git -C "$TREE" diff --name-only "$BASE...$HEAD_REF" -- "${INPUTS[@]}")" || exit 2
    if [ -z "$touched" ]; then
        echo "grafana-load: skipped; the diff touches no Grafana input, no container started"
        echo "fence: grafana-load checked $n files (0 touched, Grafana not started)"
        exit 0
    fi
    echo "grafana-load: inputs touched: $(echo $touched)"
fi

. "$TREE/spira/metrics/stack.env"
: "${GRAFANA_IMAGE:?grafana-load: stack.env gives no GRAFANA_IMAGE}" "${VL_PLUGIN:?grafana-load: stack.env gives no VL_PLUGIN}"

name="spira-grafana-load-$$"
log="" scratch="" started=0 follow="" reader=""
cleanup() {
    local out rc=$?
    [ -z "$follow$reader" ] || kill $follow $reader 2>/dev/null
    [ "$rc" = 75 ] && [ "$FORCE" != 1 ] && ctr_report_inputs grafana-load "${INPUTS[@]}"
    [ "$started" = 1 ] && { out="$(timeout 5 "${CTR[@]}" "${CTR_RM[@]}" "$name" 2>&1)" || ! timeout 5 "${CTR[@]}" inspect "$name" >/dev/null 2>&1 || echo "grafana-load: could not remove $name: ${out:-no answer from $CTR_BACKEND}" >&2; }
    rm -rf ${scratch:+"$scratch"} ${log:+"$log"}
}
trap cleanup EXIT
trap 'exit 130' INT TERM
scratch="$(mktemp -d)" || exit 2
. "$HERE/container-client.sh"
ctr_stage_config grafana-load "$TREE" "$scratch" || exit 75
echo fence-token > "$scratch/alarm-token" || exit 2
ctr_select grafana-load "$scratch" || exit 75

ctr_image_present "$GRAFANA_IMAGE" || { echo "grafana-load: could not run: $CTR_BACKEND has no $GRAFANA_IMAGE and the fence pulls nothing" >&2; exit 75; }
plugins="$(ctr_grafana_plugin_dir grafana-load "$VL_PLUGIN")" || exit 75

"${GATE[@]}" grafana-log </dev/null >/dev/null  # compiles the reader here, so the time limit below is not spent on a build; exit 3 is its answer to an empty log
[ $? = 3 ] || { echo "grafana-load: could not run: the gate binary cannot read a log" >&2; exit 75; }
log="$(mktemp)" || exit 2

prov="$(cd "$TREE/$PROV" && pwd -P)" dash="$(cd "$TREE/$DASH" && pwd -P)"
started=1
timeout "$LIMIT" "${CTR[@]}" run -d --name "$name" --user 0:0 --network none --pull never --log-driver json-file \
    -e GF_ANALYTICS_REPORTING_ENABLED=false -e GF_ANALYTICS_CHECK_FOR_UPDATES=false -e GF_ANALYTICS_CHECK_FOR_PLUGIN_UPDATES=false \
    -e GF_USERS_ALLOW_SIGN_UP=false -e GF_AUTH_ANONYMOUS_ENABLED=false -e GF_DATABASE_WAL=true \
    -e SPIRA_ALARM_URL=http://192.0.2.1:9/grafana \
    -e SPIRA_METRICS_ALERT_PATH_PING_URL=http://192.0.2.1:9 -e SPIRA_METRICS_CONCIERGE_READING_PING_URL=http://192.0.2.1:9 -e SPIRA_METRICS_ESCALATION_URL=http://192.0.2.1:9 -v "$scratch/alarm-token:/run/alarm-token:ro" \
    ${plugins:+-v "$plugins:/var/lib/grafana/plugins:ro"} -v "$prov:/etc/grafana/provisioning:ro" -v "$dash:/var/lib/grafana-dashboards:ro" \
    "$GRAFANA_IMAGE" >/dev/null || { echo "grafana-load: could not run: $CTR_BACKEND could not start $GRAFANA_IMAGE" >&2; exit 75; }

# json-file: following the journal has ended early, status 0, under a running container on a loaded host
# batch-job: follows Grafana's log until it exits; $LIMIT is the fence's cutoff
exec 3< <(exec timeout "$LIMIT" "${CTR[@]}" logs -f "$name" 2>&1)
follow=$!
# in the background so an interrupt's trap runs at once rather than after the verdict
"${GATE[@]}" grafana-log --follow "$log" <&3 >"$scratch/refused" & reader=$!
wait "$reader"; verdict=$?
reader=""

case "$verdict" in
    0) echo "fence: grafana-load checked $n files" ;;
    1)
        echo "grafana-load: Grafana $GRAFANA_IMAGE refused the tree's files:" >&2
        cat "$scratch/refused" >&2
        exit 1 ;;
    3)
        wait "$follow"; ended=$?
        follow=""
        if [ "$ended" = 124 ]; then state="still starting after ${LIMIT}s"
        elif [ "$(timeout 5 "${CTR[@]}" inspect -f '{{.State.Running}}' "$name" 2>/dev/null)" = true ]; then
            state="is running but its log follow ended (status $ended)"
        else state="exited during start"
        fi
        echo "grafana-load: could not run: Grafana $GRAFANA_IMAGE $state without refusing the tree's files; last 40 lines:" >&2
        tail -n 40 "$log" >&2
        exit 75 ;;
    *)
        echo "grafana-load: could not run: the gate binary stopped reading Grafana's log (exit $verdict)" >&2
        exit 75 ;;
esac
