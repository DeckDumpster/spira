The `disk` row now prunes a gap it has already handed to an incident, at its backoff (up to a day
apart), including a gap handed on before this change. What may be pruned is unchanged. Each prune
answers what it freed; under Podman it first runs `podman system df -v` to size what it removes.
