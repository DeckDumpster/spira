# incident.alarms

Pages the operator from the alarms section. Each wake asks the observe for the attempt record's
reading. Its answer is decided with the store's section snapshot, a declared read. Each
page-on-raise condition that is raised is paged once per raise, through `incident-pure`'s page
rule against the carried page rows. A Lifecycle section below its floor files the floor's one
standing ask, which is answered with the ask it was filed as. The Alarms section is published
as a request when its status changed, and as a quiet write when the same status is republished
before its section reaches its target latency. The decider wakes again the second after that
latency, and a failed observe or publish is asked again a cadence later. `src/lib.rs` is the
decision. `worker-host` reads and writes the attempt record, `worker-surfaces` sends the pages
and the ask, and the scheduler runs the publish as a store call.
