# trigger-warden

Files the warden's scheduled sweep bead. A wake asks for the look (`trigger.warden.observe`, a
request the store worker answers from the store and the halt file): whether the world is halted,
how many sweeps are open and when the newest closed. From the answer it files one sweep
(`trigger.warden.file`, guarded by a re-count of the open sweeps) unless the world is halted, a
sweep is open or the last sweep closed inside the cooldown; the cooldown is the cadence. When it
holds the filing for the cooldown it asks to be woken when the cooldown ends. A wake asks again a
cadence on. `src/lib.rs` is the decision.
