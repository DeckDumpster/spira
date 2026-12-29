# sentinel-call

Decides when to look at the world and whom to call into it. A tick, a `call.wanted` or the
`unit.ran` of a dwarf it started asks for an observe of the world; from the observed snapshot
and its carried state it decides each start, asked for (`unit_start`) only once a re-check
(an observe asked with the runes) still finds the world running, no release skew, the rune's
account clear and its rune file there; the preemption of the youngest
reactive dwarf for express work (`preempt`, `preempt_log`), each hold it lifts (`hold_lift`),
the metric of each start, the refusal it notes when the reason changes, and its next wake as
the soonest of the reading's deadline, a capacity pause's end and a marker still to come. The
claim view arrives as a declared store read; the observe and every other read outside the
store stay requests its runners answer. `src/plan.rs` is the pure plan of who is called: slots
go one at a time to the highest-ranked waiting bead of any rune (express, REWORK, repair, then
priority), then to the rune that has waited longest; the mender goes first and is never held.

The observe publishes no readiness: it cannot read what a publish reads. A claim view that marks
items `republish` (a planning write's `rejudge` mark, or claimable by the rule and published as
not claimable) has them judged and published again by a `store.call` of `republish-dependents`:
one call at a time, at most 100 items, each judgement asked about once. A failed call is noted
when its reason changes and asked again.
