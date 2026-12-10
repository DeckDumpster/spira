### `persona.ops` (f)

**Trigger:** Cadence `SPIRA_RUNTIME_PERSONA_OPS_SECS`, re-armed when a pass completes; `unit.ran` of its session; its own deadline timer; `persona/ops/pass`

**Reads:** The wanted sweep and its prompt from `persona/ops/pass` (each message, carried), the pause state, the world halt, the ops rune

**Writes or publishes:** Through `worker-host`: installs alert intake, writes the session brief, starts the ops session as a transient unit, stops it at the deadline, appends the ledger, prunes old sweep logs; condition on `watch/persona.ops/all` while the harness is red

**Library:** `dwarf` (`ops_sweep`), `release`

**On failure:** A tick in any state but idle is refused naming the state. A unit that never reports its end leaves the machine running, then stopping at the deadline. No wanted sweep, a halt or a missing rune ends the tick silently.
