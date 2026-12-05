#!/usr/bin/env bash
#
# metrics-stack.sh <vm|logs|collector|grafana> — start one container of the metrics stack for the
# Type=notify unit that runs it: the unit reads ready only once the service answers its health URL,
# and its main process is then conmon.
# metrics-stack.sh stop <part> <grace-secs> — stop that container in the same podman store.
set -uo pipefail
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd -P)"
. "$HERE/conf.sh"

metrics_store_flags() {
    case "${XDG_RUNTIME_DIR:-}" in /*) ;; *) printf 'metrics-stack: XDG_RUNTIME_DIR=%q must be an absolute path\n' "${XDG_RUNTIME_DIR:-}" >&2; exit 2 ;; esac
    pm=(--root "$SPIRA_METRICS_DATA/podman" --runroot "$XDG_RUNTIME_DIR/spira-metrics-podman")
}
usage() { printf 'usage: metrics-stack.sh vm|logs|collector|grafana | stop <part> <grace-secs>\n' >&2; exit 2; }
verb=start
[ "${1:-}" != stop ] || { verb=stop; shift; }
part="${1:-}"
case "$part" in vm|logs|collector|grafana) shift ;; *) usage ;; esac
if [ "$verb" = stop ]; then
    grace="${1:-}"
    case "$grace" in ''|*[!0-9]*) usage ;; esac
fi

if [ "$verb" = stop ]; then
    [ -n "${SPIRA_METRICS_DATA:-}" ] || { printf 'metrics-stack: no metrics store is configured — nothing to stop\n' >&2; exit 0; }
    metrics_store_flags
    case "$part" in vm) name=victoria-metrics ;; logs) name=victoria-logs ;; collector) name=otel-collector ;; grafana) name=grafana ;; esac
    exec podman "${pm[@]}" stop --ignore -t "$grace" "$name"  # batch-job: stop waits out the unit grace period
fi
if [ -z "${SPIRA_METRICS_DATA:-}" ]; then
    printf 'metrics-stack: SPIRA_METRICS_DATA is empty — %s stays idle\n' "$part" >&2
    systemd-notify --ready || echo 'metrics-stack: could not report ready to systemd' >&2
    [ -z "${SPIRA_METRICS_IDLE_ONCE:-}" ] || exit 0
    _conf_file="$(spira_toml_write_target)"
    _conf_stamp_0="$(conf_stamp "$_conf_file")"
    # waits-on: the config file content; cap 1 day, then the unit restarts and re-checks
    _idle_end=$((SECONDS + 86400))
    while ! conf_changed "$_conf_file" "$_conf_stamp_0" && [ "$SECONDS" -lt "$_idle_end" ]; do sleep 5; done
    exit 0
fi
case "$SPIRA_METRICS_DATA" in /*) ;; *) printf 'metrics-stack: SPIRA_METRICS_DATA must be absolute\n' >&2; exit 2 ;; esac
metrics_store_flags
command -v podman >/dev/null 2>&1 || { printf 'metrics-stack: podman not found on PATH (%s)\n' "$PATH" >&2; exit 2; }

. "$HERE/metrics/stack.env"
data="$SPIRA_METRICS_DATA"
case "$part" in vm|logs)
    minutes="${SPIRA_METRICS_FLUSH_MINUTES:-}"
    case "$minutes" in ''|*[!0-9]*|0*) printf 'metrics-stack: SPIRA_METRICS_FLUSH_MINUTES=%q is not a positive number of minutes\n' "$minutes" >&2; exit 2 ;; esac ;;
esac

mkdir -p "$data/vm" "$data/logs" "$data/collector/logs" "$data/grafana" || exit 2
timeout 5 podman "${pm[@]}" network exists "$NETWORK" || timeout 5 podman "${pm[@]}" network create "$NETWORK" >/dev/null || exit 2

# The unit reads ready when the service answers, not when podman has started the container.
await_healthy() {
    local name="$1" url="$2" running
    # waits-on: the health URL answering; the unit's TimeoutStartSec ends the wait, and a container that exited ends it at once
    while ! curl -fsS -m 2 -o /dev/null "$url" >/dev/null 2>&1; do
        running="$(timeout 5 podman "${pm[@]}" inspect --format '{{.State.Running}}' "$name" 2>/dev/null)"
        [ "$running" = true ] || { printf 'metrics-stack: %s exited before answering %s\n' "$name" "$url" >&2; exit 1; }
        sleep 1
    done
    conmon="$(timeout 5 podman "${pm[@]}" inspect --format '{{.State.ConmonPid}}' "$name")"
    case "$conmon" in ''|*[!0-9]*) printf 'metrics-stack: no conmon pid for %s\n' "$name" >&2; exit 1 ;; esac
    systemd-notify --ready "MAINPID=$conmon" || { echo 'metrics-stack: could not report ready to systemd' >&2; exit 1; }
}
start_container() {
    local name="$1" url="$2"; shift 2
    podman "${pm[@]}" "$@" || exit $?  # batch-job: returns once the container is started, pulling its image first if need be
    await_healthy "$name" "$url"
    exit 0
}

# passthrough hands the unit's own stdout and stderr to the container, so no process relays them.
common=(run --rm --replace --network "$NETWORK" --cgroups=split --sdnotify=ignore -d --log-driver=passthrough --security-opt no-new-privileges)

case "$part" in
vm)
    start_container victoria-metrics "http://127.0.0.1:8428/health" "${common[@]}" --name victoria-metrics -e "GOMAXPROCS=$VM_GOMAXPROCS" \
        -p 127.0.0.1:8428:8428 -v "$data/vm:/storage" "$VM_IMAGE" \
        -storageDataPath=/storage -retentionPeriod="$RETENTION" -httpListenAddr=:8428 -inmemoryDataFlushInterval="${minutes}m"
    ;;
logs)
    keep="${SPIRA_OTEL_KEEP_DAYS:?metrics-stack: SPIRA_OTEL_KEEP_DAYS unset}"
    case "$keep" in ''|*[!0-9]*|0) printf 'metrics-stack: SPIRA_OTEL_KEEP_DAYS=%q is not a positive number of days\n' "$keep" >&2; exit 2 ;; esac
    start_container victoria-logs "http://127.0.0.1:9428/health" "${common[@]}" --name victoria-logs -e "GOMAXPROCS=$VL_GOMAXPROCS" \
        -p 127.0.0.1:9428:9428 -v "$data/logs:/storage" "$VL_IMAGE" \
        -storageDataPath=/storage -retentionPeriod="${keep}d" -httpListenAddr=:9428 -inmemoryDataFlushInterval="${minutes}m"
    ;;
collector)
    otel="${SPIRA_RUN:?metrics-stack: SPIRA_RUN unset}/otel"
    mkdir -p "$otel" || exit 2
    start_container otel-collector "http://127.0.0.1:13133/" "${common[@]}" --name otel-collector -e "GOMAXPROCS=$COLLECTOR_GOMAXPROCS" \
        -p 127.0.0.1:4318:4318 -p 127.0.0.1:13133:13133 \
        -v "$HERE/metrics/collector.yaml:/etc/otelcol/config.yaml:ro" \
        -v "$otel:/otel:ro" -v "$data/collector:/state" \
        "$COLLECTOR_IMAGE" --config=/etc/otelcol/config.yaml
    ;;
grafana)
    addr="${SPIRA_METRICS_GRAFANA_ADDR:-}"
    host="${addr%:*}"; port="${addr##*:}"
    case "$host" in ''|0.0.0.0|::|'[::]'|'*') printf 'metrics-stack: SPIRA_METRICS_GRAFANA_ADDR=%q is empty or a wildcard — grafana stays down\n' "$addr" >&2; exit 2 ;; esac
    case "$port" in ''|*[!0-9]*) printf 'metrics-stack: SPIRA_METRICS_GRAFANA_ADDR=%q has no numeric port\n' "$addr" >&2; exit 2 ;; esac
    cred="$data/grafana.credential"
    if [ ! -s "$cred" ]; then
        ( umask 077; head -c 24 /dev/urandom | base64 | tr -d '/+=\n' > "$cred" ) || exit 2
    fi
    chmod 600 "$cred" || exit 2
    [ -n "${SPIRA_METRICS_PAGE_URL:-}" ] || echo 'metrics-stack: SPIRA_METRICS_PAGE_URL is empty — metric alerts page nobody' >&2
    start_container grafana "http://$addr/api/health" "${common[@]}" --name grafana -e "GOMAXPROCS=$GRAFANA_GOMAXPROCS" \
        --user 0:0 -p "$host:$port:3000" \
        -e GF_SECURITY_ADMIN_PASSWORD__FILE=/run/credential \
        -e GF_ANALYTICS_REPORTING_ENABLED=false -e GF_ANALYTICS_CHECK_FOR_UPDATES=false -e GF_ANALYTICS_CHECK_FOR_PLUGIN_UPDATES=false -e GF_USERS_ALLOW_SIGN_UP=false -e GF_AUTH_ANONYMOUS_ENABLED=false -e "GF_INSTALL_PLUGINS=$VL_PLUGIN" \
        -e "SPIRA_PAGE_URL=${SPIRA_METRICS_PAGE_URL:-http://127.0.0.1:9/unconfigured}" \
        -v "$cred:/run/credential:ro" -v "$data/grafana:/var/lib/grafana" \
        -v "$HERE/metrics/grafana/provisioning:/etc/grafana/provisioning:ro" \
        -v "$HERE/metrics/grafana/dashboards:/var/lib/grafana-dashboards:ro" \
        "$GRAFANA_IMAGE"
    ;;
esac
