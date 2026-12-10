# intake-gh-closeout

Settles the GitHub issue of every bead the store recorded as landed, superseded or dropped. A wake
asks whether the world is halted (`intake.gh_closeout.observe`, a request the group's runner
answers from the halt file); the store's pending close-outs arrive as a declared fact. With the
world running and something pending, the answer asks for one drain (`intake.gh_closeout.drain`,
keyed by the pending rows and their attempt counts), which the GitHub worker runs. A wake asks
again a cadence on, and so does a finished drain. `src/lib.rs` is the decision.
