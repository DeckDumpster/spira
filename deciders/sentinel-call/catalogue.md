### `sentinel-call` (a)

**Trigger:** 60 s; early wake on `lifecycle/`, `readiness/`, `planning/`; `call.wanted` from the `call-wanted` decider and the reconciler; `unit.ran` of a dwarf it started; `throttle/queue`

**Reads:** World halt and drain, release skew, capacity pause (each read again with the rune file by an observe just before a start), live dwarves per rune from the unit manager, ready work per rune from the claim view (a declared store read), urgent and express work, the queue throttle stamp

**Writes or publishes:** Starts one transient unit per call (`sentinel-call.unit_start`, in `worker-host`); may stop the youngest reactive dwarf to free a slot for express work (`preempt`, logged by `preempt_log`); a metric per call; a `republish-dependents` store call for the items the claim view marks `republish`

**Library:** `deciders::sentinel_call` (the decider and its pure plan)

**On failure:** A failed ready read is unknown, never zero, so no call is made on it. A failed start is not counted as a live slot. A started unit is carried in flight until its `unit.ran` or until the observe no longer lists it. A gate that refuses (halt, skew, capacity, ceiling) is noted only when the reason changes.
