### `sentinel-pass` (a)

**Trigger:** 120 s; early wake on `lifecycle/`, `readiness/`, `planning/`, `deliveries/`; `unit.ran` of the landing or reflect unit it started

**Reads:** Content rows, lifecycle rows, ready counts, live units, holder liveness, landing status, skew, and twelve watchtower detectors, all in one probe

**Writes or publishes:** Lifecycle events (holder dead, wait holds, ask withdrawn), holds and unholds, reclaim facts, closes of landed red trackers, labels and notes, stop of a dead-lease holder, the landing unit (`sentinel-pass.landing_start` starts `landing-pass land`, the gated landing pass that screens handed-on branches and requests their gates, as one transient unit; refused while that unit is active or activating), the reflect unit, an ask to the Concierge, a `queue.starved` incident event, a phase metric; emits `call.wanted`

**Hosts the runner of** `sentinel-pass.stop_doomed`, which the `doomed-stop` decider requests.

**Library:** `sentinel`, `dwarf`

**On failure:** Store writes are compare-and-set on the row version; a mismatch is a normal race and the next pass re-reads. `sentinel-pass.recompute_blocked` always fails, naming the store verb that does not exist. An unreadable row list makes no lifecycle decision that pass. An ask is refused while an open ask carries the same subject.
