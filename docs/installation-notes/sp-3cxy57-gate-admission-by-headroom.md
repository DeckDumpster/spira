# sp-3cxy57: gates are admitted by measured headroom, and a certifies-nothing item takes no gate

`spira.certify_par` / `SPIRA_CERTIFY_PAR` no longer limits gates: the gate worker starts a gate
while the host's cpu and io pressure (`some avg10`) are at or under `SPIRA_GATE_CPU_SOME_AVG10_MAX`
(default 80) and `SPIRA_GATE_IO_SOME_AVG10_MAX` (default 20, now applied whether or not a round
is open) and `MemAvailable` is at or over `SPIRA_GATE_MEM_AVAILABLE_MIN_MIB` (default 1024). Two keys are
new and must be present in `spira.toml` (`gate_cpu_some_avg10_max`, `gate_mem_available_min_mib`).
The gate worker starts its gates with `SPIRA_GATE_CALLER=gate-worker`, so the gate takes no `gate-admission`
slot of its own; a gate run by hand still does. The key `certify_par` stays in the config until a
release that does not read it is in force.

A queue.forge repository that declares tiers its gate runs none of is admitted to its batch in
the landing pass that first sees the branch, with no gate job queued. The queue interval is
pushed as `spira_landing_queue_wait_seconds{repo,interval}` and drawn on the queue and landing
dashboard.

A gate queue job file gains `submitted_at` (epoch seconds, default 0); older files read as 0 and push no interval.
