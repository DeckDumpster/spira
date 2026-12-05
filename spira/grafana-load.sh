#!/usr/bin/env bash
#
# grafana-load.sh — start the pinned Grafana on the tree's provisioning and dashboards; fail on what it refuses.
#
#   grafana-load.sh --base REF [--tree DIR] [--head REF] [--gate-bin PATH] [--timeout SECS] | --force
#
# Runs only when the diff base...head touches spira/metrics/grafana/, spira/metrics/stack.env or
# spira/metrics-stack.sh; any other branch pays one git diff. The image and plugin are the
# ones stack.env gives the live unit, and the mounts are the live unit's, read-only, in a
# throwaway container of the default podman store, never the metrics store. Grafana's verdict is
# read by `gate grafana-log`: any level=error line from the provisioners fails, printed verbatim.
#
# Not covered: what Grafana checks only when a rule evaluates or a panel queries, against live
# data sources (a bad query, an unknown metric, a rule that errors on NoData), and anything
# that needs the production credential, the page URL or the network the live unit joins.

# covers: spira/grafana-load.sh spira/metrics/grafana/* spira/metrics/stack.env spira/metrics-stack.sh
set -uo pipefail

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
    GATE=(timeout "$LIMIT" cargo run -q --manifest-path "$TREE/Cargo.toml" -p gate --)
fi
PROV="spira/metrics/grafana/provisioning" DASH="spira/metrics/grafana/dashboards"

n="$(find "$TREE/$PROV" "$TREE/$DASH" -type f 2>/dev/null | wc -l)"
[ "$n" -gt 0 ] || { echo "grafana-load: the tree carries no file under $PROV or $DASH" >&2; exit 1; }

if [ "$FORCE" != 1 ]; then
    [ -n "$BASE" ] || { echo "grafana-load: no base given (--base)" >&2; exit 2; }
    touched="$(git -C "$TREE" diff --name-only "$BASE...$HEAD_REF" -- spira/metrics/grafana/ spira/metrics/stack.env spira/metrics-stack.sh)" || exit 2
    if [ -z "$touched" ]; then
        echo "grafana-load: skipped; the diff touches no Grafana input, no container started"
        echo "fence: grafana-load checked $n files (0 touched, Grafana not started)"
        exit 0
    fi
    echo "grafana-load: inputs touched: $(echo $touched)"
fi

. "$TREE/spira/metrics/stack.env"
: "${GRAFANA_IMAGE:?grafana-load: stack.env gives no GRAFANA_IMAGE}" "${VL_PLUGIN:?grafana-load: stack.env gives no VL_PLUGIN}"
command -v podman >/dev/null 2>&1 || { echo "grafana-load: podman not found on PATH" >&2; exit 2; }

"${GATE[@]}" grafana-log </dev/null >/dev/null  # compiles the reader here, so no poll below waits on a build; exit 3 is its answer to an empty log
[ $? = 3 ] || { echo "grafana-load: the gate binary cannot read a log" >&2; exit 2; }

name="spira-grafana-load-$$"
log="$(mktemp)" || exit 2
cleanup() {
    local out
    out="$(timeout 30 podman rm -f -t 0 -v "$name" 2>&1)" || echo "grafana-load: could not remove $name: ${out:-no answer from podman}" >&2
    rm -f "$log"
}
trap cleanup EXIT
trap 'exit 130' INT TERM

prov="$(cd "$TREE/$PROV" && pwd -P)" dash="$(cd "$TREE/$DASH" && pwd -P)"
# batch-job: pulls the pinned image when the store lacks it
timeout "$LIMIT" podman run -d --name "$name" --user 0:0 \
    -e GF_ANALYTICS_REPORTING_ENABLED=false -e GF_ANALYTICS_CHECK_FOR_UPDATES=false -e GF_ANALYTICS_CHECK_FOR_PLUGIN_UPDATES=false \
    -e GF_USERS_ALLOW_SIGN_UP=false -e GF_AUTH_ANONYMOUS_ENABLED=false -e "GF_INSTALL_PLUGINS=$VL_PLUGIN" \
    -e SPIRA_PAGE_URL=http://127.0.0.1:9/unconfigured \
    -v "$prov:/etc/grafana/provisioning:ro" -v "$dash:/var/lib/grafana-dashboards:ro" \
    "$GRAFANA_IMAGE" >/dev/null || { echo "grafana-load: podman could not start $GRAFANA_IMAGE" >&2; exit 2; }

verdict=3 deadline=$((SECONDS + LIMIT))
# waits-on: Grafana's log, read each round; capped by $LIMIT
while [ "$SECONDS" -lt "$deadline" ]; do
    timeout 5 podman logs "$name" >"$log" 2>&1
    "${GATE[@]}" grafana-log <"$log" >/dev/null; verdict=$?
    [ "$verdict" != 3 ] && break
    [ "$(timeout 5 podman inspect -f '{{.State.Running}}' "$name" 2>/dev/null)" = true ] || break
    sleep 2
done
timeout 5 podman logs "$name" >"$log" 2>&1

if [ "$verdict" = 1 ]; then
    echo "grafana-load: Grafana $GRAFANA_IMAGE refused the tree's files:" >&2
    "${GATE[@]}" grafana-log <"$log" >&2
    exit 1
fi
if [ "$verdict" != 0 ]; then
    state="still starting after ${LIMIT}s"
    [ "$(timeout 5 podman inspect -f '{{.State.Running}}' "$name" 2>/dev/null)" = true ] || state="exited during start"
    echo "grafana-load: Grafana $GRAFANA_IMAGE $state; last 40 lines:" >&2
    tail -n 40 "$log" >&2
    exit 1
fi
timeout 5 podman exec "$name" wget -q -O /dev/null http://127.0.0.1:3000/api/health || {
    echo "grafana-load: Grafana finished provisioning but its health endpoint did not answer; last 40 lines:" >&2
    tail -n 40 "$log" >&2
    exit 1
}
echo "fence: grafana-load checked $n files"
