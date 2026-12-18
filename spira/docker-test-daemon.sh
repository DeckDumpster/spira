#!/usr/bin/env bash
# docker-test-daemon.sh <podman args> — the main process of spira-test-docker.service: the host's
# podman (spira/deps.toml says why it is the host's), started from a program the release ships.
globals=() root= previous=
for word in "$@"; do
    [ "$word" != system ] || break
    [ "$previous" != --root ] || root="$word"
    globals+=("$word")
    previous="$word"
done
# An entry whose container the storage cannot fetch fails every listing: remove it before serving.
/usr/bin/podman "${globals[@]}" ps --all --external --format '{{.ID}} {{.Status}}' |
    while read -r id status; do
        if [ "$status" = Storage ] || ! /usr/bin/podman "${globals[@]}" inspect --format '{{.ID}}' "$id" </dev/null >/dev/null 2>&1; then
            /usr/bin/podman "${globals[@]}" rm --force "$id" >&2
        fi
    done
# No listing names a lost volume's directory. A listing that failed is not an empty one.
if [ -d "$root/volumes" ] && volumes="$(/usr/bin/podman "${globals[@]}" volume ls --quiet)" && [ -z "$volumes" ]; then
    /usr/bin/podman unshare find "$root/volumes" -mindepth 1 -delete >&2
fi
exec /usr/bin/podman "$@"
