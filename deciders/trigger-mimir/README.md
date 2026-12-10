# trigger-mimir

Files the Mimir persona's retrospective bead. A wake asks for the look (`trigger.mimir.observe`, a
request the store worker answers from the store, the halt file, the watermark file, git over every
registered repository and the strand detector), handing it the pinned config and when the last
pass finished, which the decider carries and takes from the `persona/mimir/pass` topic. From the
answer it files one bead (`trigger.mimir.file`, guarded by a re-count of the open triggers) when
the gap since the last pass has passed, the landings since the watermark reach the interval, or an
invalid-closed row stands, unless the world is halted, a trigger is open, the lane is not admitted
or a filing was made inside the gap, which the decider carries. It asks to be woken when the time
condition next holds. A wake asks again a cadence on. `src/lib.rs` is the decision.
