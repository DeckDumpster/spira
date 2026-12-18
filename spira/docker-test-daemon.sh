#!/usr/bin/env bash
# docker-test-daemon.sh <podman args> — the main process of spira-test-docker.service: the host's
# podman (spira/deps.toml says why it is the host's), started from a program the release ships.
exec /usr/bin/podman "$@"
