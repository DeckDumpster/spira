### `persona.ops`

**Trigger:** A change to the ops rune; a message on `persona/ops/pass`, `world/state` or `stop/#`; the end of its session (`unit.ran`); its own wake (a pause's end, a turn's gap after a failed attempt while fewer than the runs that raise an ask are red, the session's deadline); at least `SPIRA_RUNTIME_PERSONA_OPS_SECS` between two turns

**Reads:** The wanted sweep and its prompt from each message on `persona/ops/pass`, carried; the pause state, the world halt, the live sessions and the ops rune through `persona.ops.observe` of `worker-host`

**Writes or publishes:** Through `worker-host`: installs alert intake, writes the session brief, appends the ledger and prunes old sweep logs; through the unit manager: starts the ops session as a transient unit and stops it at its deadline; condition on `watch/persona.ops/all` while the harness is red

**Library:** `deciders`; `dwarf` (`ops_sweep`) and `release` in `worker-host`

**On failure:** A wake in any state but idle starts nothing. A request that times out or is lost at a restart ends its phase as its failure does; an unanswered `unit.start` is never re-sent but settled by `unit.facts` (running, ended, never started, or unreadable and so stopped). A unit that never reports its end leaves the machine running, then stopping at the deadline. No wanted sweep, a halt or a missing rune ends the pass silently.
