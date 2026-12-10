# trigger-groom

Files the groomer's scheduled hygiene bead. A wake asks for the look (`trigger.groom.observe`, a
request the store worker answers from the store, the repository map, the halt file and git),
handing it the pinned config and when the last pass finished, which the decider carries and takes
from the `persona/groom/pass` topic. From the answer it files one bead (`trigger.groom.file`,
guarded by a re-count of the open triggers) unless the world is halted, a trigger is open, the lane
is not admitted, the score is under its bound or the last pass's cooldown has not ended; then it
asks to be woken when the cooldown ends. A wake asks again a cadence on. `src/lib.rs` is the
decision; it also holds what the warden and Mimir triggers share: the bead, the filing and the
labels a trigger dedups on.
