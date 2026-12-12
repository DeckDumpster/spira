# batcher.forge

The forge-batch state machine of each `queue` repository. A wake, a forge delivery or a hand-off
(`work.submitted`, `queue.step.cut_wanted`) asks for an observe, handed the pool the store
listed; its answer is decided against the carry, the open batches the store's rounds show and
the effects in flight the store's journal lists. An idle repository with an open batch hands its
settlement to `queue.step` (`batch.settle_wanted`) and arms the merge queue; otherwise it cuts a
round (`fetch`, `assemble`) and asks to open its batch, adopting a batch the store already holds
for the round's members instead of opening a second. A refused open writes a red verdict and
forgets the round; a member that conflicts two cuts running at one tip is withdrawn. `src/decide.rs` is the
contract's side; `src/lib.rs` is the machine and its `TABLE`.
