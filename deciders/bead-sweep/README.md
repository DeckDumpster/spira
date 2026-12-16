# bead-sweep

Classifies every live bead as OK, BLOCKED, HELD, ASK or SUSPECT. A wake asks `bead-sweep.observe`,
the row's runner, for what lies in files: scoped stops and reservations, open integrations, the
repositories that land by pull request, and the Concierge's mail about the beads held on an ask. The turn that hears the observe is given its declared
reads: the live content beads (every live bd status, no limit; the decider judges which are open
through `nonwork-pure`, the non-work scope, and compares no bd status), the lifecycle
rows in the swept states, the rows of the beads named that hold no live row (`list --ids` with the
ids it carried), and the sentinel call's carry, which says what the scheduler judged of the task
room. It judges the world once the ids read covers every bead named without a live row; when they
do not, it carries those ids, unjournaled, and asks again.

An open bead with no lifecycle row, a row still OPEN, and a READY or REWORK row whose claim inputs
were never written are sent to `bead-sweep.repair`, a batch at a time; its answer is observed again
and judged with what it repaired, each repair reported once on `watch/bead-sweep/event`. Each
item's SUSPECT lines are held on `watch/bead-sweep/<id>`, a scoped stop's on `all`, keeping the
text they were first said with while their keys stand. It wakes on a change to what it reads, and at
the next threshold the world crosses by time alone.

A turn that hears the observe and has no facts decides nothing and takes the pass again on the
shared retry schedule (`decider::retry_at_ms`); a judged pass ends the run of failures.

An `ask` hold is SUSPECT only when no question was delivered for it, as `hold-sweep`'s `delivered`
judges it from the open asks and the Concierge's mail; how long a delivered one has waited is the
hold sweep's to say. When that cannot be read, one line on `all` says so and no hold is judged.
