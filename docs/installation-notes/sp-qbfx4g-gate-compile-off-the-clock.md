# Compiling inside the gate's steps is off the gate's clocks

- `gate.log`'s `phases=` gains `gate-build:<s>` (`base-gate-build`) before `gate` (`base-gate`): the seconds that
  phase spent compiling. `gate:<s>` no longer includes them, so it can be read against `SPIRA_GATE_BUDGET`.
- A repository's `gate.steps` that compiles must let cargo's status lines reach the gate's output (no `-q`, no
  stderr held in a file), or the compile counts against the cap as before.

No configuration key or value changes.
