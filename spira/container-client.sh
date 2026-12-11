# container-client.sh — the container client a gate fence starts its containers with. Sourced, never executed.
#
# Source conf.sh first. ctr_select <fence> <scratch-dir> reads SPIRA_CONTAINER_BACKEND and
# SPIRA_DOCKER_HOST and fills CTR (the client argv) and CTR_RM (the force-remove verb); it returns 1
# after printing one line naming the backend, the endpoint and the cause. A backend that is unfit is
# never replaced by the other one.

ctr_select() {   # ctr_select <fence> <scratch-dir>
    local fence="$1" scratch="$2" ep info rc
    CTR=() CTR_RM=() CTR_BACKEND="" CTR_ENDPOINT=""
    case "${SPIRA_CONTAINER_BACKEND:-}" in
        "podman")  # batch-job: a case label, no call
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

ctr_image_present() {   # ctr_image_present <image>
    if [ "$CTR_BACKEND" = podman ]; then timeout 5 "${CTR[@]}" image exists "$1" 2>/dev/null
    else timeout 5 "${CTR[@]}" image inspect "$1" >/dev/null 2>&1; fi
}

ctr_storage_dir() {   # prints the directory the daemon keeps its layers in, none for a backend whose storage the caller names; 1 when the daemon will not say
    local dir
    [ "$CTR_BACKEND" = docker ] || return 0
    dir="$(timeout 5 "${CTR[@]}" info --format '{{.DockerRootDir}}' 2>/dev/null)" && [ -n "$dir" ] \
        || { echo "$1: container backend docker at $CTR_ENDPOINT: the daemon reports no storage directory" >&2; return 1; }
    printf '%s\n' "$dir"
}

ctr_stage_config() {   # ctr_stage_config <fence> <tree> <scratch-dir> [refusal-suffix]: source the tree's config, staged against the live one
    local fence="$1" tree="$2" scratch="$3" toml
    toml="$(TMPDIR="$scratch" release config-stage "$tree")" || { echo "$fence: cannot stage the tree config delta${4:-}" >&2; return 1; }
    export SPIRA_TOML="$toml"
    . "$tree/spira/conf.sh" || return 1
}
