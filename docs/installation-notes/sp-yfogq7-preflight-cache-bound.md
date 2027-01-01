New configuration key `SPIRA_PREFLIGHT_CACHE_BUDGET_GIB` (default 30): the round image preflight now
removes its least recently used cache and podman images to keep `SPIRA_PREFLIGHT_CACHE_ROOT` under it,
and `gate-sweep.sh` removes preflight containers whose run is gone. Failed removals are appended to
`$SPIRA_RUN/run-guard.log`.
