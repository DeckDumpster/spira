# worker-git

The worker program for git, rounds and gates: the gate worker's queue and branch-tip work
(`gate.worker.observe`, `tip`, `claim`, `discard`, `recover`, `retain_output` and `complete`, with
the hold a tip earns by ending without a verdict twice), the VM pool's section
(`roundvm.section.observe` and `publish`), and every runner of `batcher.local` and
`batcher.forge`: the fetch, assembly, staging and corpus; certify and the image build and clean;
rebase-stale, redrive and stopping a round's scopes; land, promote, eject, abandon and pause; and
a forge batch's opening, arming and shots. Their legs start here as transient units.

`program.json` names the effects it runs. A task requests one by its own name; the scheduler sends
it here as one message, under the effect's own deadline, and turns the reply into the effect's
outcome. A program that is not running, or answers past the deadline, fails the request naming
the program.

What each task does next is decided in the scheduler; the gate leg itself starts there as a unit.
