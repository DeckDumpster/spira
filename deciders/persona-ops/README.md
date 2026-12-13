# persona-ops

Decides when the Ops persona's session is wanted, started, stopped at its deadline and recorded.
A wake in `Idle` asks `persona.ops.observe` (the halt, the rune, the live sessions, the drain and
the account's pause, with the sweep last said wanted). From the snapshot it skips the pass, records
it as waiting (`capacity`, `draining`, `paused`) or goes on: install the alert intake, brief the
session, start it as a unit keyed by the run, record it awake. The session's end (`unit.ran`) is
recorded and cleaned up once; a session still running a deadline after it started is stopped. A
failed attempt before the session starts is a harness red, held as a condition once it has run three
cadences.

A request that times out or is lost at a restart ends its phase as its failure does. A `unit.start`
with no answer is never asked again, which could run two sessions: `unit.facts` says whether the
session runs, ran or never started, and a unit that cannot be read is stopped and counted red.
The run's `unit.ran` arriving before the start is answered records the session as ended, since an
ended unit may already read as never started.

`persona/ops/pass` is heard message by message, so a `finished` that follows a `wanted` before the
next turn leaves the sweep wanted. The state is carried on the task's own stream; a session running
when the scheduler restarts is resumed from it and its deadline re-armed.

Requests keep the keys and deadlines they had; `worker-host` runs the four that touch files and the
unit manager runs the session's start, stop and facts.
