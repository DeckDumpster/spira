# queue-lock-age

Watches that each queue lock someone holds is touched (the lock or its heartbeat) within `SPIRA_PREFLIGHT_WALL_SECS`. It declares no step: a gap that stands past the grace is handed to an incident as `reconciler:queue-lock-age`.
