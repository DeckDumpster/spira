#!/usr/bin/env bash
#
# grafana-load.sh — start the pinned Grafana on the tree's provisioning and dashboards; fail on what it refuses,
# then drill the alert rules the branch changes (`gate alert-drill`).
#
#   grafana-load.sh --base REF [--tree DIR] [--head REF] [--gate-bin PATH] [--timeout SECS] [--drill-timeout SECS] [--drill-quiet SECS] | --force
#
# Runs only when the diff base...head touches spira/metrics/grafana/, spira/metrics/alert-routes/, spira/metrics/stack.env,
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
# The drill runs when the diff touches the alerting files, the routes, spira/metrics/alert-drills/, this script
# or the drill's source, after a load that passed. It drills the rules whose rule file, drill or
# notification path the branch changes, and every rule for this script or the drill's source. A
# rule's `for` is shortened with the group interval, so it adds nothing to the drill's cutoff.
# It exits 1 naming a rule that did not fire.
#
# `gate run-guard` removes this run's containers when this process ends without removing them
# itself; what it cannot remove it names in $SPIRA_RUN/run-guard.log (in TMPDIR where that is unwritable).
#
# Not covered: a panel's queries, and anything that needs the production credential, the alarm
# receiver or the network the live unit joins.

# covers: spira/grafana-load.sh spira/container-client.sh spira/metrics/grafana/* spira/metrics/alert-routes/* spira/metrics/stack.env spira/metrics-stack.sh
set -uo pipefail
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd -P)"

TREE="$PWD" BASE="" HEAD_REF=HEAD FORCE=0 GATE=() LIMIT=300 DRILL_LIMIT=240 DRILL_QUIET=45
while [ $# -gt 0 ]; do
    case "$1" in
        --tree) TREE="$2"; shift 2 ;;
        --base) BASE="$2"; shift 2 ;;
        --head) HEAD_REF="$2"; shift 2 ;;
        --gate-bin) GATE=("$2"); shift 2 ;;
        --timeout) LIMIT="$2"; shift 2 ;;
        --drill-timeout) DRILL_LIMIT="$2"; shift 2 ;;
        --drill-quiet) DRILL_QUIET="$2"; shift 2 ;;
        --force) FORCE=1; shift ;;
        *) echo "grafana-load: unknown argument: $1" >&2; exit 2 ;;
    esac
done
DRILL_GATE=("${GATE[@]}")
if [ ${#GATE[@]} = 0 ]; then
    # batch-job: compiles the tree's gate, then drills every rule's stack at its cutoff
    DRILL_GATE=(timeout 600 cargo run -q --manifest-path "$TREE/Cargo.toml" -p gate --)
    # batch-job: compiles the tree's own gate, which a release older than this step lacks the subcommand of
    # outlives the log follower's $LIMIT, so the limit is never reported as the reader failing
    GATE=(timeout "$((LIMIT + 30))" cargo run -q --manifest-path "$TREE/Cargo.toml" -p gate --)
fi
INPUTS=(spira/metrics/grafana/ spira/metrics/alert-routes/ spira/metrics/stack.env spira/metrics-stack.sh spira/container-client.sh spira/grafana-load.sh gate/src/run_guard.rs)
DRILL_INPUTS=(spira/metrics/grafana/provisioning/alerting/ spira/metrics/alert-routes/ spira/metrics/alert-drills/ spira/grafana-load.sh gate/src/alert_drill.rs gate/src/run_guard.rs)
PROV="spira/metrics/grafana/provisioning" DASH="spira/metrics/grafana/dashboards"

n="$(find "$TREE/$PROV" "$TREE/$DASH" -type f 2>/dev/null | wc -l)"
[ "$n" -gt 0 ] || { echo "grafana-load: the tree carries no file under $PROV or $DASH" >&2; exit 1; }

load=1 drill=1
[ -d "$TREE/$PROV/alerting" ] || drill=0   # no rules, nothing to drill
if [ "$FORCE" != 1 ]; then
    [ -n "$BASE" ] || { echo "grafana-load: no base given (--base)" >&2; exit 2; }
    touched="$(git -C "$TREE" diff --name-only "$BASE...$HEAD_REF" -- "${INPUTS[@]}")" || exit 2
    drilled="$(git -C "$TREE" diff --name-only "$BASE...$HEAD_REF" -- "${DRILL_INPUTS[@]}")" || exit 2
    [ -n "$drilled" ] || drill=0
    if [ -z "$touched" ]; then
        load=0
        echo "grafana-load: skipped; the diff touches no Grafana input, Grafana not started to load"
        echo "fence: grafana-load checked $n files (0 touched, Grafana not started)"
        [ "$drill" = 1 ] || exit 0
    else
        echo "grafana-load: inputs touched: $(echo $touched)"
    fi
fi

. "$TREE/spira/metrics/stack.env"
: "${GRAFANA_IMAGE:?grafana-load: stack.env gives no GRAFANA_IMAGE}" "${VL_PLUGIN:?grafana-load: stack.env gives no VL_PLUGIN}"

name="spira-grafana-load-$$"
log="" scratch="" started=0 follow="" reader="" drilling="" drill_started=0 guard=""
drill_name="spira-alert-drill-$$"
cleanup() {
    local rc=$? leftovers="" c kind pids p own="" clean=1
    [ -z "$follow$reader" ] || kill $follow $reader 2>/dev/null
    [ "$started" != 1 ] || { ctr_remove "$name" & own=$!; }
    [ -z "$drilling" ] || { kill "$drilling" 2>/dev/null; wait "$drilling"; }
    if [ "$drill_started" = 1 ]; then
        leftovers="$(ctr_names "^$drill_name-")" || { clean=0; echo "grafana-load: could not list the $drill_name- containers" >&2; }
        for kind in g v; do   # a store goes after the Grafana in its network namespace: podman refuses it before
            pids=""
            for c in $(grep -E -- "-$kind[0-9]+\$" <<<"$leftovers"); do ctr_remove "$c" & pids="$pids $!"; done
            for p in $pids; do wait "$p" || clean=0; done
        done
    fi
    [ -z "$own" ] || wait "$own" || clean=0
    # A stop of the unit ends the removals above too, so the guard stands down only after all passed.
    [ -z "$guard" ] || [ "$clean" != 1 ] || kill "$guard" 2>/dev/null
    [ "$rc" = 75 ] && [ "$FORCE" != 1 ] && ctr_report_inputs grafana-load "${INPUTS[@]}" spira/metrics/alert-drills/ gate/src/alert_drill.rs
    rm -rf ${scratch:+"$scratch"} ${log:+"$log"}
}
trap cleanup EXIT
trap 'exit 130' INT TERM
scratch="$(mktemp -d)" || exit 2
. "$HERE/container-client.sh"
ctr_stage_config grafana-load "$TREE" "$scratch" || exit 75
echo fence-token > "$scratch/alarm-token" || exit 2
ctr_select grafana-load "$scratch" || exit 75

images=("$GRAFANA_IMAGE")
[ "$drill" = 0 ] || images+=("${VM_IMAGE:?grafana-load: stack.env gives no VM_IMAGE}")
for image in "${images[@]}"; do
    ctr_image_present "$image" || { echo "grafana-load: could not run: $CTR_BACKEND has no $image and the fence pulls nothing" >&2; exit 75; }
done
plugins="$(ctr_grafana_plugin_dir grafana-load "$VL_PLUGIN")" || exit 75

guard_log="$SPIRA_RUN/run-guard.log"
mkdir -p "$SPIRA_RUN" 2>/dev/null && { : >>"$guard_log"; } 2>/dev/null || guard_log="${TMPDIR:-/tmp}/spira-run-guard.log"
guard_exe="$("${DRILL_GATE[@]}" run-guard exe </dev/null)" && mkdir "$scratch/guard" \
    || { echo "grafana-load: could not run: the gate binary cannot guard this run's containers" >&2; exit 75; }
exec {ready_fd}< <(exec "$guard_exe" run-guard watch "$scratch/guard" "$$" "$guard_log" "$name" "$drill_name" "${CTR_RM[*]}" "$LIMIT" -- "${CTR[@]}" </dev/null)
guard=$!
read -r -t 60 -u "$ready_fd" ready && [ "$ready" = ready ] \
    || { echo "grafana-load: could not run: the guard of this run's containers did not start" >&2; exit 75; }
exec {ready_fd}<&-
# the client every container start goes through
CTR_START=("$guard_exe" run-guard client "$scratch/guard" "$LIMIT" "${#CTR[@]}" "${CTR[@]}")

drill_rules() {   # exits with the drill's verdict
    local force=() rc
    [ "$FORCE" != 1 ] || force=(--force)
    mkdir "$scratch/drill" || exit 2
    drill_started=1
    "${DRILL_GATE[@]}" alert-drill --tree "$TREE" --work "$scratch/drill" --base "$BASE" --head "$HEAD_REF" "${force[@]}" \
        --name "$drill_name" --vm-image "$VM_IMAGE" --grafana-image "$GRAFANA_IMAGE" --plugins "$plugins" \
        --token "$scratch/alarm-token" --remove "${CTR_RM[*]}" --limit "$DRILL_LIMIT" --quiet "$DRILL_QUIET" -- "${CTR_START[@]}" </dev/null & drilling=$!
    wait "$drilling"; rc=$?
    drilling=""
    exit "$rc"
}
[ "$load" = 1 ] || drill_rules

"${GATE[@]}" grafana-log </dev/null >/dev/null  # compiles the reader here, so the time limit below is not spent on a build; exit 3 is its answer to an empty log
[ $? = 3 ] || { echo "grafana-load: could not run: the gate binary cannot read a log" >&2; exit 75; }
log="$(mktemp)" || exit 2

"${GATE[@]}" alert-routes --provisioning "$TREE/$PROV" --routes "$TREE/spira/metrics/alert-routes" --out "$scratch/provisioning" </dev/null || { echo "grafana-load: the tree's notification routes do not assemble" >&2; exit 1; }
prov="$scratch/provisioning" dash="$(cd "$TREE/$DASH" && pwd -P)"
started=1
timeout "$LIMIT" "${CTR_START[@]}" run -d --name "$name" --user 0:0 --network none --pull never --log-driver json-file \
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
    0)
        echo "fence: grafana-load checked $n files"
        [ "$drill" = 0 ] || drill_rules ;;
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
