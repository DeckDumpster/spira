#!/usr/bin/env bash
# docker-test-daemon.sh <podman args> — the main process of spira-test-docker.service: the host's
# podman (spira/deps.toml says why it is the host's), started from a program the release ships.
globals=()
for word in "$@"; do
    [ "$word" != system ] || break
    globals+=("$word")
done
# A lost run root takes the database, not the containers' storage.
/usr/bin/podman "${globals[@]}" ps --all --external --format '{{.ID}} {{.Status}}' |
    while read -r id status; do
        [ "$status" != Storage ] || /usr/bin/podman "${globals[@]}" rm --force "$id" >&2
    done
exec /usr/bin/podman "$@"
