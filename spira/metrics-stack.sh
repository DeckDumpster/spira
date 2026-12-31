#!/usr/bin/env bash
#
# metrics-stack.sh alarms — run the receiver Grafana posts its alert notifications to.
# metrics-stack.sh <vm|logs|collector|grafana> — start one container of the metrics stack on the
# declared container backend for the Type=notify unit that runs it: the unit reads ready only once
# the service prints its ready line. Its main process is then conmon (podman), or this launcher
# holding the attached client (docker), named spira-dockerrun so the unit can tell.
# metrics-stack.sh stop <part> <grace-secs> — stop that container on the same backend.
# metrics-stack.sh probe — post an empty notification from the running Grafana to the address it was
# given, and say `taken` or `refused`.
set -uo pipefail
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd -P)"

metrics_select_backend() {
    case "${XDG_RUNTIME_DIR:-}" in /*) ;; *) printf 'metrics-stack: XDG_RUNTIME_DIR=%q must be an absolute path\n' "${XDG_RUNTIME_DIR:-}" >&2; exit 2 ;; esac
    ctr_select metrics-stack "$XDG_RUNTIME_DIR/spira-metrics-client" || exit 2
    # Podman on Linux runs the container under this unit, in a store of the stack's own. A Mac's runs in
    # a machine it shares with everything else, as docker's does under the daemon: DAEMON says which.
    DAEMON=1
    if [ "$CTR_BACKEND" = podman ] && [ -d /proc/self ]; then
        DAEMON="" CTR+=(--root "$SPIRA_METRICS_DATA/podman" --runroot "$XDG_RUNTIME_DIR/spira-metrics-podman")
    fi
}
OWNER_LABEL=spira.metrics_data
# The daemon is shared and these names are common: only a container labelled with this install's data
# directory is ours to stop or remove. A container already gone is a success.
daemon_stop() {
    local out
    if ! out="$(timeout 5 "${CTR[@]}" container inspect --format "{{index .Config.Labels \"$OWNER_LABEL\"}}" "$1" 2>&1)"; then
        case "$out" in *"o such container"*|*"o such object"*) return 0 ;; esac
        printf '%s\n' "$out" >&2
        return 2
    fi
    [ "$out" = "$SPIRA_METRICS_DATA" ] || { printf 'metrics-stack: container %s on this daemon is not labelled for %s — leaving it alone\n' "$1" "$SPIRA_METRICS_DATA" >&2; return 2; }
    # One deadline for the whole stop, inside the unit's TimeoutStopSec.
    local grace="$2" end=$((SECONDS + $2 + 5)) signalled="" wait_for rc
    # `stop` can stall before it signals, so the signal is sent on its own first.
    if timeout -k 1 2 "${CTR[@]}" kill --signal TERM "$1" >/dev/null 2>&1; then
        signalled=1
        wait_for=$((end - SECONDS - 3))
        timeout -k 1 "$((wait_for > 1 ? wait_for : 1))" "${CTR[@]}" wait "$1" >/dev/null 2>&1  # batch-job: waits out the grace
        [ $? != 124 ] || grace=0
    fi
    wait_for=$((end - SECONDS))
    [ -z "$signalled" ] || [ "$wait_for" -lt 5 ] || wait_for=5
    out="$(timeout -k 1 "$((wait_for > 1 ? wait_for : 1))" "${CTR[@]}" stop -t "$grace" "$1" 2>&1)"; rc=$?  # batch-job: stop waits out the grace
    [ "$rc" != 0 ] || return 0
    [ "$rc" != 124 ] || [ -z "$signalled" ] || [ "$grace" = 0 ] || return 0
    case "$out" in *"o such container"*) return 0 ;; esac
    printf '%s\n' "$out" >&2
    return 2
}
usage() { printf 'usage: metrics-stack.sh vm|logs|collector|grafana|alarms|probe | stop <part> <grace-secs>\n' >&2; exit 2; }
# The ip:port a Grafana container posts to, from SPIRA_METRICS_ALARM_ADDR.
alarm_target() {
    local spec="${SPIRA_METRICS_ALARM_ADDR:-}" addr
    [ -n "$spec" ] || { printf 'metrics-stack: SPIRA_METRICS_ALARM_ADDR is empty (auto:PORT, or ip:port) — alerts would reach nobody\n' >&2; return 2; }
    addr="$spec"
    # `auto` is resolved by the receiver's own code, so both sides name one address.
    case "$spec" in auto:*)
        addr="$(timeout 5 incident grafana-alarms address)" || { printf 'metrics-stack: SPIRA_METRICS_ALARM_ADDR=%q did not resolve\n' "$spec" >&2; return 2; } ;;
    esac
    case "${addr%:*}" in
        ''|0.0.0.0|::|'[::]'|'*'|127.*|localhost|::1|'[::1]')
            printf 'metrics-stack: SPIRA_METRICS_ALARM_ADDR=%q is empty, a wildcard or loopback — a container cannot reach it\n' "$spec" >&2; return 2 ;;
    esac
    case "$addr" in *:*) ;; *) addr="$addr:" ;; esac
    case "${addr##*:}" in ''|*[!0-9]*) printf 'metrics-stack: SPIRA_METRICS_ALARM_ADDR=%q has no numeric port\n' "$spec" >&2; return 2 ;; esac
    printf '%s\n' "$addr"
}
# Posts an empty notification from a Grafana container to each ip:port in turn and leaves in `reached`
# the first the receiver took. A container network may hold the host's own address as its own.
TEST_POST='printf "Authorization: Bearer %s\n" "$(cat /run/alarm-token)" | curl -fsS -o /dev/null -m 3 -H @- --data "{\"alerts\":[]}"'
REACH_POST="$TEST_POST"' --retry 3 --retry-connrefused --retry-delay 1 "$1"'
PROBE_POST="if $TEST_POST"' "$SPIRA_ALARM_URL"; then echo taken; else echo refused; fi'
alarm_reach() {
    local at
    local -a probe
    if [ -z "$DAEMON" ]; then
        probe=(run --rm --replace --name grafana-alarm-probe --network "$NETWORK" --cgroups=disabled --sdnotify=ignore)
    else
        probe=(run --rm --network "$NETWORK" --label "$OWNER_LABEL=$SPIRA_METRICS_DATA" "${host_alias[@]}")
    fi
    probe+=(--security-opt no-new-privileges --user 0:0 -v "$SPIRA_METRICS_DATA/grafana-alarm.credential:/run/alarm-token:ro" --entrypoint sh "$GRAFANA_IMAGE" -c "$REACH_POST" probe)
    for at in "$@"; do
        # The first run pulls the image.
        if timeout 600 "${CTR[@]}" "${probe[@]}" "http://$at/grafana"; then reached="$at"; return 0; fi
    done
    printf 'metrics-stack: the alarm receiver answered a Grafana container at none of: %s — grafana stays down\n' "$*" >&2
    return 2
}
# The token Grafana's posts carry. Linked into place, so of two starting units one wins whole.
alarm_credential() {
    local cred="$SPIRA_METRICS_DATA/grafana-alarm.credential" tmp
    if [ ! -s "$cred" ]; then
        tmp="$(umask 077; mktemp "$SPIRA_METRICS_DATA/.alarm-XXXXXX")" || return 2
        head -c 24 /dev/urandom | base64 | tr -d '/+=\n' > "$tmp" || return 2
        ln "$tmp" "$cred" 2>/dev/null
        rm -f "$tmp"
    fi
    [ -s "$cred" ] && chmod 600 "$cred" || return 2
}
verb=start
[ "${1:-}" != stop ] || { verb=stop; shift; }
part="${1:-}"
case "$part" in
    vm) name=victoria-metrics own_grace=75 ;;
    logs) name=victoria-logs own_grace=75 ;;
    collector) name=otel-collector own_grace=20 ;;
    grafana) name=grafana own_grace=20 ;;
    alarms) [ "$verb" = start ] || usage ;;
    probe) [ "$verb" = start ] || usage ;;
    *) usage ;;
esac
shift

# The engine client takes the engine's lock and store before it signals, and can stall on them past
# the unit's deadline: under the unit's conmon the container is signalled here, needing neither.
signalled="" outlived=""
if [ "$verb" = stop ]; then
    grace="${1:-}"
    case "$grace" in ''|*[!0-9]*) usage ;; esac
    if [ "$(cat "/proc/${MAINPID:-0}/comm" 2>/dev/null)" = conmon ]; then
        read -r -a payload < "/proc/$MAINPID/task/$MAINPID/children"
        for pid in "${payload[@]}"; do
            kill -TERM "$pid" || continue
            signalled=1
            timeout "$grace" tail --pid="$pid" -s 0.1 -f /dev/null
            [ $? != 124 ] || outlived=1
        done
    fi
fi
. "$HERE/conf.sh"
. "$HERE/container-client.sh"

if [ "$verb" = stop ]; then
    [ -n "${SPIRA_METRICS_DATA:-}" ] || { printf 'metrics-stack: no metrics store is configured — nothing to stop\n' >&2; exit 0; }
    metrics_select_backend
    [ -z "$DAEMON" ] || { daemon_stop "$name" "$grace"; exit; }
    # A signalled container needs the client only for bookkeeping; cut, systemd ends what is left.
    bound=$((grace + 5))
    [ -z "$signalled" ] || bound=5
    # The grace is spent: the client only has to kill what is left.
    [ -z "$outlived" ] || grace=0
    timeout -k 1 "$bound" "${CTR[@]}" stop --ignore -t "$grace" "$name"  # batch-job: stop waits out the unit grace period
    rc=$?
    [ "$rc" != 0 ] && [ -n "$signalled" ] || exit "$rc"
    # A signalled service that exited has its data written; the client can then find `--rm` got there first.
    [ "$rc" = 124 ] || [ -z "$outlived" ] || exit "$rc"
    printf 'metrics-stack: the %s stop client exited %s within %ss; %s was already signalled\n' "$CTR_BACKEND" "$rc" "$bound" "$name" >&2
    exit 0
fi
if [ "$part" = probe ]; then
    [ -n "${SPIRA_METRICS_DATA:-}" ] || { printf 'metrics-stack: no metrics store is configured — nothing to probe\n' >&2; exit 2; }
    metrics_select_backend
    exec timeout -k 1 8 "${CTR[@]}" exec grafana sh -c "$PROBE_POST"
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
if [ "$part" = alarms ]; then
    alarm_target >/dev/null || exit 2
    mkdir -p "$SPIRA_METRICS_DATA" && alarm_credential || exit 2
    exec incident grafana-alarms  # batch-job: serves for the unit's life
fi
metrics_select_backend

. "$HERE/metrics/stack.env"
data="$SPIRA_METRICS_DATA"
case "$part" in vm|logs)
    minutes="${SPIRA_METRICS_FLUSH_MINUTES:-}"
    case "$minutes" in ''|*[!0-9]*|0*) printf 'metrics-stack: SPIRA_METRICS_FLUSH_MINUTES=%q is not a positive number of minutes\n' "$minutes" >&2; exit 2 ;; esac ;;
esac

mkdir -p "$data/vm" "$data/logs" "$data/grafana" || exit 2
if [ -z "$DAEMON" ]; then
    # The first call on a new store sets it up, which can take far longer than a later one.
    timeout 60 "${CTR[@]}" network create --ignore "$NETWORK" >/dev/null || exit 2
else
    # The units start together and docker has no --ignore: losing the race to create is not a failure.
    timeout 5 "${CTR[@]}" network inspect "$NETWORK" >/dev/null 2>&1 \
        || err="$(timeout 5 "${CTR[@]}" network create "$NETWORK" 2>&1)" \
        || timeout 5 "${CTR[@]}" network inspect "$NETWORK" >/dev/null 2>&1 \
        || { printf '%s\n' "$err" >&2; exit 2; }
fi

# Ready is the service's own ready line on the pipe its output arrives on; TimeoutStartSec is the deadline.
start_container() {
    local name="$1" ready="$2" line notified=0 conmon client_rc=1 stopping=""
    forwarder=""
    shift 2
    if [ -n "$DAEMON" ]; then
        # The container runs under the daemon, outside the unit's cgroup: only this stops it.
        trap 'daemon_stop "$name" "$own_grace"; exit 0' TERM
        # docker run has no --replace.
        daemon_stop "$name" "$own_grace" || exit 2
        timeout 5 "${CTR[@]}" rm -f "$name" >/dev/null 2>&1
    elif [ "$name" = grafana ]; then
        # Not the stores: a second signal to one could end it mid-flush.
        # No ExecStop runs for a unit still starting, and a container not yet up, or not yet handling
        # the signal, drops it: it is sent until the client exits, or systemd would kill at its deadline.
        trap '[ -z "$forwarder" ] || kill "$forwarder" 2>/dev/null' EXIT
        trap 'stopping=1; [ -n "$forwarder" ] || { while :; do timeout -k 1 2 "${CTR[@]}" kill --signal TERM "$name" >/dev/null 2>&1; sleep 1; done & forwarder=$!; }' TERM
    fi
    while IFS= read -r line; do
        printf '%s\n' "$line"
        case "$line" in "metrics-stack: $CTR_BACKEND run exited "*) client_rc="${line##* }" ;; esac
        [ "$notified" = 0 ] && [ -z "$stopping" ] || continue
        case "$line" in *"$ready"*) ;; *) continue ;; esac
        if [ -z "$DAEMON" ]; then
            while :; do
                conmon="$(timeout 5 "${CTR[@]}" inspect --format '{{.State.ConmonPid}}' "$name")" && break
                [ "$?" = 124 ] || break
                printf 'metrics-stack: %s inspect of %s got no answer in 5s; asking again until TimeoutStartSec\n' "$CTR_BACKEND" "$name" >&2
            done
            case "$conmon" in ''|*[!0-9]*) printf 'metrics-stack: no conmon pid for %s\n' "$name" >&2; exit 1 ;; esac
            systemd-notify --ready "MAINPID=$conmon" || { echo 'metrics-stack: could not report ready to systemd' >&2; exit 1; }
        else
            [ ! -d /proc/self ] || printf spira-dockerrun > "/proc/$$/comm" || exit 1
            systemd-notify --ready || { echo 'metrics-stack: could not report ready to systemd' >&2; exit 1; }
        fi
        notified=1
        # From here the unit's ExecStop stops the container.
        [ -n "$DAEMON" ] || trap - TERM
    done < <("${CTR[@]}" "$@" 2>&1; echo "metrics-stack: $CTR_BACKEND run exited $?")  # batch-job: attached for the container's life
    printf 'metrics-stack: %s output ended\n' "$name" >&2
    [ -z "$stopping" ] || exit 0
    [ -n "$DAEMON" ] || exit 1
    # A client can die and leave its container running. Its status is the unit's, so a clean stop is not a failure.
    daemon_stop "$name" "$own_grace"
    exit "$client_rc"
}

if [ -z "$DAEMON" ]; then
    common=(run --rm --replace --network "$NETWORK" --cgroups=split --sdnotify=ignore --security-opt no-new-privileges)
else
    common=(run --rm --network "$NETWORK" --label "$OWNER_LABEL=$SPIRA_METRICS_DATA" --security-opt no-new-privileges)
fi

case "$part" in
vm)
    start_container victoria-metrics "starting server at" "${common[@]}" --name victoria-metrics -e "GOMAXPROCS=$VM_GOMAXPROCS" \
        -p 127.0.0.1:8428:8428 -v "$data/vm:/storage" "$VM_IMAGE" \
        -storageDataPath=/storage -retentionPeriod="$RETENTION" -httpListenAddr=:8428 -inmemoryDataFlushInterval="${minutes}m"
    ;;
logs)
    keep="${SPIRA_OTEL_KEEP_DAYS:?metrics-stack: SPIRA_OTEL_KEEP_DAYS unset}"
    case "$keep" in ''|*[!0-9]*|0) printf 'metrics-stack: SPIRA_OTEL_KEEP_DAYS=%q is not a positive number of days\n' "$keep" >&2; exit 2 ;; esac
    start_container victoria-logs "started server at" "${common[@]}" --name victoria-logs -e "GOMAXPROCS=$VL_GOMAXPROCS" \
        -p 127.0.0.1:9428:9428 -v "$data/logs:/storage" "$VL_IMAGE" \
        -storageDataPath=/storage -retentionPeriod="${keep}d" -httpListenAddr=:9428 -inmemoryDataFlushInterval="${minutes}m"
    ;;
collector)
    start_container otel-collector "Everything is ready" "${common[@]}" --name otel-collector -e "GOMAXPROCS=$COLLECTOR_GOMAXPROCS" \
        -p 127.0.0.1:4318:4318 \
        -v "$HERE/metrics/collector.yaml:/etc/otelcol/config.yaml:ro" \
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
    alarms_at="$(alarm_target)" || exit 2
    alarm_credential || exit 2
    # docker names the host only when asked; podman always does.
    host_alias=() alias=host.containers.internal
    [ -z "$DAEMON" ] || [ "$CTR_BACKEND" != docker ] || { alias=host.docker.internal; host_alias=(--add-host "$alias:host-gateway"); }
    case "$SPIRA_METRICS_ALARM_ADDR" in auto:*)
        alarm_reach "$alarms_at" "$alias:${alarms_at##*:}" || exit 2
        alarms_at="$reached" ;;
    esac
    timeout 60 gate alert-routes --provisioning "$HERE/metrics/grafana/provisioning" --routes "$HERE/metrics/alert-routes" --out "$data/grafana-provisioning" || { printf 'metrics-stack: the notification routes do not assemble\n' >&2; exit 2; }
    # A silence that outlasts either retention swallows a resolution, and the alarm's topic stays firing.
    start_container grafana "HTTP Server Listen" "${common[@]}" "${host_alias[@]}" --name grafana -e "GOMAXPROCS=$GRAFANA_GOMAXPROCS" \
        --user 0:0 -p "$host:$port:3000" \
        -e GF_SECURITY_ADMIN_PASSWORD__FILE=/run/credential \
        -e GF_ANALYTICS_REPORTING_ENABLED=false -e GF_ANALYTICS_CHECK_FOR_UPDATES=false -e GF_ANALYTICS_CHECK_FOR_PLUGIN_UPDATES=false -e GF_USERS_ALLOW_SIGN_UP=false -e GF_AUTH_ANONYMOUS_ENABLED=false -e "GF_INSTALL_PLUGINS=$VL_PLUGIN" \
        -e GF_DATABASE_WAL=true \
        -e GF_UNIFIED_ALERTING_RESOLVED_ALERT_RETENTION=720h -e GF_UNIFIED_ALERTING_NOTIFICATION_LOG_RETENTION=720h \
        -e "SPIRA_ALARM_URL=http://$alarms_at/grafana" \
        -v "$cred:/run/credential:ro" -v "$data/grafana-alarm.credential:/run/alarm-token:ro" -v "$data/grafana:/var/lib/grafana" \
        -v "$data/grafana-provisioning:/etc/grafana/provisioning:ro" \
        -v "$HERE/metrics/grafana/dashboards:/var/lib/grafana-dashboards:ro" \
        "$GRAFANA_IMAGE"
    ;;
esac
