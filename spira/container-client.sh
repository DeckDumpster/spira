# container-client.sh — the declared backend's client, for the gate fences and the metrics launcher. Sourced, never executed.
#
# Source conf.sh first. ctr_select <fence> <scratch-dir> reads SPIRA_CONTAINER_BACKEND and
# SPIRA_DOCKER_HOST and fills CTR (the client argv) and CTR_RM (the force-remove verb); it returns 1
# after printing one line naming the backend, the endpoint and the cause. A backend that is unfit is
# never replaced by the other one. Where the check runner can start no container (WORK_NO_CONTAINERS), asking
# for a sound backend ends the fence: not run here, exit 0, left to the gate.

ctr_left_to_gate() {   # ctr_left_to_gate <fence>: ends the script where no container can be started
    [ "${WORK_NO_CONTAINERS:-}" = 1 ] || return 0
    echo "$1: not run here, left to the gate: this check runner cannot start a container; the gate runs it before the branch lands"
    exit 0
}

ctr_select() {   # ctr_select <fence> <scratch-dir>
    local fence="$1" scratch="$2" ep info rc
    CTR=() CTR_RM=() CTR_BACKEND="" CTR_ENDPOINT=""
    case "${SPIRA_CONTAINER_BACKEND:-}" in
        "podman")  # batch-job: a case label, no call
            ctr_left_to_gate "$fence"
            CTR_BACKEND=podman CTR=(podman) CTR_RM=(rm -f -t 0 -v)  # batch-job: the argv only; each caller bounds its own calls
            command -v podman >/dev/null 2>&1 || { echo "$fence: container backend podman: podman is not on PATH" >&2; return 1; }
            ;;
        "docker")  # batch-job: a case label, no call
            ep="${SPIRA_DOCKER_HOST:-}"
            CTR_BACKEND=docker CTR_ENDPOINT="$ep" CTR_RM=(rm -f -v)
            case "$ep" in
                unix:///?*) ;;
                *) echo "$fence: container backend docker at '$ep': SPIRA_DOCKER_HOST is not a unix:// URL with an absolute path" >&2; return 1 ;;
            esac
            ctr_left_to_gate "$fence"
            CTR=(env -u DOCKER_HOST -u DOCKER_CONTEXT -u DOCKER_TLS_VERIFY -u DOCKER_CERT_PATH -u DOCKER_API_VERSION
                 "DOCKER_CONFIG=$scratch/docker-config" docker -H "$ep")  # batch-job: the argv only; each caller bounds its own calls
            mkdir -p "$scratch/docker-config" || return 1
            info="$(timeout 5 "${CTR[@]}" info --format '{{json .}}' 2>&1)"; rc=$?
            if [ "$rc" = 127 ]; then
                echo "$fence: container backend docker at $ep: the docker client is not runnable (${info##*$'\n'})" >&2; return 1
            elif [ "$rc" != 0 ]; then
                echo "$fence: container backend docker at $ep: the endpoint does not answer (${info##*$'\n'})" >&2; return 1
            fi
            case "$info" in
                *'name=rootless'*) ;;
                *) echo "$fence: container backend docker at $ep: the daemon is not rootless" >&2; return 1 ;;
            esac
            ;;
        *)
            echo "$fence: container backend '${SPIRA_CONTAINER_BACKEND:-}': SPIRA_CONTAINER_BACKEND is not podman or docker" >&2; return 1 ;;
    esac
}

ctr_names() {   # ctr_names <name-regex>: prints the containers whose name matches, each once; 1 when the backend will not list them
    local out try
    for try in 1 2 3; do
        out="$(timeout 30 "${CTR[@]}" ps -a --filter "name=$1" --format '{{.Names}}' 2>/dev/null)" && { [ -z "$out" ] || printf '%s\n' "$out" | sort -u; return 0; }
    done
    return 1
}

ctr_remove() {   # ctr_remove <name>...: removes each container, asking again after a refusal, and confirms it is gone; 1 naming any still there
    local c try gone err left=0
    for c in "$@"; do
        for ((try = 0; try < ${CTR_RM_TRIES:-3}; try++)); do
            err="$(timeout "${CTR_RM_SECS:-90}" "${CTR[@]}" "${CTR_RM[@]}" "$c" 2>&1 >/dev/null)"
            gone="$(ctr_names "^$c\$")" && [ -z "$gone" ] && continue 2
        done
        echo "could not remove $c: ${CTR_BACKEND:-the backend} still lists it: ${err##*$'\n'}" >&2
        left=1
    done
    return "$left"
}

preflight_keep() {   # preflight_keep <cache-root> <budget-gib|""> <log> <lock-wait-secs>: removes dead preflight runs' containers and, given a budget, brings the root under it
    local root="$1" log="$3"
    (
        flock -w "$4" 9 || exit 0
        said="$(_preflight_keep "$root" "$2" 9>&- 2>&1)"
        [ -z "$said" ] || printf '%s\n' "$said" | tee -a "$log" >&2
    ) 9>"$root/keep.lock"
}

_preflight_live() { [ "$1" != "$$" ] && kill -0 "$1" 2>/dev/null; }

# The gate waits on this: its removals share 300 s, one attempt each, the rest left to the next sweep.
_preflight_keep() {
    local root="$1" gib="$2" c pid m live=0 names until=$((SECONDS + 300))
    if [ "$CTR_BACKEND" = podman ]; then
        [ -d "$root/storage" ] || return 0
        CTR=(podman --root "$root/storage" --runroot "$root/run")
    fi
    names="$(ctr_names "^spira-round-image-preflight-")" \
        || { echo "preflight-keep: $CTR_BACKEND would not list the containers under $root; nothing removed" >&2; return 0; }
    for c in $names; do
        pid="${c#spira-round-image-preflight-}"; pid="${pid%-pkgs}"
        if _preflight_live "$pid"; then live=1
        elif [ "$SECONDS" -ge "$until" ]; then echo "preflight-keep: out of time; $c is left for the next sweep" >&2
        else CTR_RM_SECS=$((until - SECONDS)) CTR_RM_TRIES=1 ctr_remove "$c" || :
        fi
    done
    for m in "$root"/running/*; do
        [ -e "$m" ] || continue
        if _preflight_live "${m##*/}"; then live=1; else rm -f "$m"; fi
    done
    [ -n "$gib" ] && [ "$live" = 0 ] || return 0
    _preflight_trim "$root" $((gib * 1048576))
}

_preflight_kib() {   # the podman store holds other uids' files, so it is measured inside the user namespace
    local in=()
    [ "$CTR_BACKEND" != podman ] || in=("${CTR[@]}" unshare)
    timeout 600 "${in[@]}" du -sk "$1" 2>/dev/null | cut -f1
}

_preflight_used() { stat -c %Y "$1" 2>/dev/null || echo 0; }

_preflight_trim() {   # _preflight_trim <root> <budget-kib>: least recently used cache and images first; call only with no preflight running
    local root="$1" max="$2" have when kind what in=() err
    have="$(_preflight_kib "$root")"
    [ -n "$have" ] || { echo "preflight-keep: could not measure $root; its bound is not applied" >&2; return 0; }
    [ "$have" -gt "$max" ] || return 0
    rm -rf "$root"/tmp/*
    [ "$CTR_BACKEND" != podman ] || { in=("${CTR[@]}" unshare); timeout 600 "${CTR[@]}" image prune -f >/dev/null 2>&1; }
    while read -r when kind what; do
        have="$(_preflight_kib "$root")"
        [ -n "$have" ] && [ "$have" -gt "$max" ] || break
        if [ "$kind" = cache ]; then
            err="$(timeout 600 "${in[@]}" rm -rf "$root/cache/$what" 2>&1)" || echo "preflight-keep: could not remove $root/cache/$what: ${err##*$'\n'}" >&2
        else
            err="$(timeout 600 "${CTR[@]}" rmi "$what" 2>&1 >/dev/null)" || echo "preflight-keep: could not remove image $what: ${err##*$'\n'}" >&2
        fi
    done < <({
        for what in "$root"/cache/*; do
            [ -z "$(ls -A "$what" 2>/dev/null)" ] || echo "$(_preflight_used "$root/used/cache") cache ${what##*/}"
        done
        [ "$CTR_BACKEND" != podman ] || timeout 60 "${CTR[@]}" images --format '{{.Repository}}:{{.Tag}}' 2>/dev/null \
            | while read -r what; do [ "$what" = "<none>:<none>" ] || echo "$(_preflight_used "$root/used/${what//[\/:]/_}") image $what"; done
    } | sort -s -n -k1,1)
    have="$(_preflight_kib "$root")"
    [ -z "$have" ] || [ "$have" -le "$max" ] || echo "preflight-keep: $root holds ${have} KiB, over its bound of ${max} KiB, with nothing more to remove" >&2
}

ctr_unanswered() {   # ctr_unanswered <rc> <output>: the client's own last line, or that it gave none in time
    if [ "$1" = 124 ]; then echo "no answer within 5s"; else local o="${2##*$'\n'}"; echo "${o:-exit $1}"; fi
}

ctr_image_present() {   # ctr_image_present <fence> <image>: 0 present, 1 absent, 2 after saying why the backend could not tell
    local out rc try
    for try in 1 2; do
        if [ "$CTR_BACKEND" = podman ]; then
            out="$(timeout 5 "${CTR[@]}" image exists "$2" 2>&1 >/dev/null)"; rc=$?
            case "$rc" in 0|1) return "$rc" ;; esac
        else
            out="$(timeout 5 "${CTR[@]}" image inspect "$2" 2>&1 >/dev/null)"; rc=$?
            [ "$rc" = 0 ] && return 0
            case "$out" in *"No such image"*) return 1 ;; esac   # docker ends 1 on any error, so only its words say absent
        fi
    done
    echo "$1: could not run: $CTR_BACKEND could not say whether it has $2, asked twice ($(ctr_unanswered "$rc" "$out")); this is the host, not the branch" >&2
    return 2
}

ctr_storage_dir() {   # prints the directory the daemon keeps its layers in, none for a backend whose storage the caller names; 1 when the daemon will not say
    local dir rc
    [ "$CTR_BACKEND" = docker ] || return 0
    dir="$(timeout 5 "${CTR[@]}" info --format '{{.DockerRootDir}}' 2>&1)"; rc=$?
    [ "$rc" = 0 ] || { echo "$1: container backend docker at $CTR_ENDPOINT: the daemon did not say where it keeps its storage ($(ctr_unanswered "$rc" "$dir"))" >&2; return 1; }
    [ -n "$dir" ] || { echo "$1: container backend docker at $CTR_ENDPOINT: the daemon reports no storage directory" >&2; return 1; }
    printf '%s\n' "$dir"
}

ctr_stage_config() {   # ctr_stage_config <fence> <tree> <scratch-dir> [refusal-suffix]: source the tree's config, staged against the live one
    local fence="$1" tree="$2" scratch="$3" toml
    toml="$(TMPDIR="$scratch" release config-stage "$tree")" || { echo "$fence: cannot stage the tree config delta${4:-}" >&2; return 1; }
    export SPIRA_TOML="$toml"
    . "$tree/spira/conf.sh" || return 1
}

ctr_grafana_plugin_dir() {   # ctr_grafana_plugin_dir <fence> "<plugin id> <version>": prints the live unit's installed copy of that plugin's directory, nothing when the host keeps none; 1 after saying why it cannot
    local fence="$1" id="${2%% *}" ver="${2##* }" dir have
    if [ -z "${SPIRA_METRICS_DATA:-}" ]; then
        echo "$fence: no installed copy of the Grafana plugin $id $ver on this host (SPIRA_METRICS_DATA is empty); Grafana starts without it, so what only the plugin decides is not judged" >&2
        return 0
    fi
    dir="$SPIRA_METRICS_DATA/grafana/plugins"
    have="$(grep -m1 '"version"' "$dir/$id/plugin.json" 2>/dev/null | sed 's/.*"version"[[:space:]]*:[[:space:]]*"\([^"]*\)".*/\1/')"
    [ "$have" = "$ver" ] || { echo "$fence: could not run: $dir/$id holds ${have:+version }${have:-no plugin}, not the pinned $id $ver; a fence downloads nothing, the live unit installs it when it starts on an empty data directory" >&2; return 1; }
    printf '%s\n' "$dir"
}

ctr_report_inputs() {   # ctr_report_inputs <step> <path>...: appends the step's inputs to the file STEP_INPUTS_FILE names; a step with no inputs, or no file named, reports none
    local step="$1" body="" p
    shift
    [ -n "${STEP_INPUTS_FILE:-}" ] && [ "$#" -gt 0 ] || return 0
    for p in "$@"; do p="${p//\\/\\\\}"; body+="${body:+,}\"${p//\"/\\\"}\""; done
    mkdir -p "$(dirname "$STEP_INPUTS_FILE")" && printf '{"step":"%s","inputs":[%s]}\n' "$step" "$body" >> "$STEP_INPUTS_FILE"
}
