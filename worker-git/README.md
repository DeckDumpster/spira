# worker-git

The worker program for git, rounds and gates: the gate worker's queue and branch-tip work
(`gate.worker.observe`, `tip`, `claim`, `discard`, `recover`, `retain_output` and `complete`, with
the hold a tip earns by ending without a verdict twice) and the VM pool's section
(`roundvm.section.observe` and `publish`).

`program.json` names the effects it runs. A task requests one by its own name; the scheduler sends
it here as one message and turns the reply into the effect's outcome. A program that is not
running, or answers past the effect's deadline, fails the request naming the program.

Which job a slot takes, and when, is decided in the scheduler; the gate leg itself starts there
as a unit.
