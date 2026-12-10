### `sentinel-pass` (a)

**Trigger:** 120 s; early wake on `lifecycle/`, `readiness/`, `planning/`, `deliveries/`; `unit.ran` of the landing unit it started

**Reads:** Content rows, lifecycle rows, live units, holder liveness, and twelve watchtower detectors, all in one probe

**Writes or publishes:** Lifecycle events (holder dead, wait holds, ask withdrawn), holds and unholds, reclaim facts, closes of landed red trackers, labels and notes, stop of a dead-lease holder, a phase metric

**Hosts the runners of** `sentinel-pass.stop_doomed`, which the `doomed-stop` decider requests; of `sentinel-pass.landing_start` (starts `landing-pass land`, the gated landing pass that screens handed-on branches and requests their gates, as one transient unit; refused while that unit is active or activating) and `sentinel-pass.ask`, which the `landing-start` and `landing-stale` deciders request; and of `sentinel-pass.pilgrimage_close`, `incident_event`, `recompute_blocked`, `content_label` and `reflect`, which the `pilgrimage-close`, `queue-starved`, `recompute-blocked`, `open-children` and `reflect-judge` deciders request. The `call-wanted` decider emits `call.wanted`.

**Library:** `sentinel`, `dwarf`

**On failure:** Store writes are compare-and-set on the row version; a mismatch is a normal race and the next pass re-reads. `sentinel-pass.recompute_blocked` always fails, naming the store verb that does not exist. An unreadable row list makes no lifecycle decision that pass. An ask is refused while an open ask carries the same subject.
