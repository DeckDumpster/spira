# worker-git

The worker program for git, rounds and gates: the gate worker's queue and branch-tip work
(`gate.worker.observe`, `tip`, `claim`, `discard`, `recover`, `retain_output` and `complete`, with
the hold a tip earns by ending without a verdict twice), the VM pool's section
(`roundvm.section.observe` and `publish`), and every runner of `batcher.local` and
`batcher.forge`: the fetch, assembly, staging and corpus; certify and the image build and clean;
rebase-stale, redrive and stopping a round's scopes; land, promote, eject, abandon and pause; and
a forge batch's opening, arming and shots. Their legs start here as transient units.

It also runs the landing chain's outside work: `sift`'s observe, base fetch and send-back (with
its log copy); `landing`'s observe, fetch, deliveries, reopen, event, ask (the concierge's mail), rebase, confine, force-push
and pull-request create and automerge; `publish`'s observe, pushes, pull-request create and close,
run cancel and rerun, CI start, record, retire and settle; and `queue.step`'s observe, forge read,
push, pull-request close, run cancel and rerun, the record, and the queue binary's judgement,
eject, reconcile and sweep units. The scheduler keeps what only writes the store, sends mail or
publishes a `pr/` topic, and hands the publisher the open topics an observe's input carries before
sending it here.

It also runs the watchers' git and release reads: `watch.skew`'s observe and its refresh (fetch,
fast-forward, release build, verify and activate, then the overrides), `watch.ci_spill`'s observe,
`steward-change`'s observe, `watch.throughput`'s observe and its round-record clear, and
`watch.transitions`' observe with its phase gauges. A refresh whose activation restarts the
scheduler stops this program with it, and the open request comes back lost at the restart.

`program.json` names the effects it runs. A task requests one by its own name; the scheduler sends
it here as one message, under the effect's own deadline, and turns the reply into the effect's
outcome. A program that is not running, or answers past the deadline, fails the request naming
the program.

What each task does next is decided in the scheduler; the gate leg itself starts there as a unit.
